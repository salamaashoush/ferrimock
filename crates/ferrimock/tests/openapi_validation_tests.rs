#![cfg(all(feature = "spec", feature = "api"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::Path;
use std::sync::Arc;

use http::StatusCode;
use lean_string::LeanString;
use serde_json::{Value as JsonValue, json};
use tokio::sync::RwLock;

use ferrimock::api::{MockApiConfig, MockApiState, create_mock_router};
use ferrimock::config::serve::{Behaviour, ValidationMode};
use ferrimock::core::{World, WorldSettings};
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::server::MockState;
use ferrimock::spec::bind::rest::RestBackend;
use ferrimock::spec::infer::openapi::parse_openapi;
use ferrimock::spec::source::load_schema;
use ferrimock::spec::validate::{
    CONTRACT_VIOLATION_TYPE_URI, CONTRACT_WARNINGS_HEADER, ContractValidator,
    PROBLEM_JSON_CONTENT_TYPE, ValidationDirection, ViolationLocation, clear_violations_for_world,
    validate_format, violations_for_world,
};
use ferrimock::types::RequestContext;

const OPENAPI_30_SHOP: &str = r#"
openapi: 3.0.3
info:
  title: Shop 3.0
  version: "1.0.0"
paths:
  /orders:
    get:
      operationId: listOrders
      parameters:
        - name: limit
          in: query
          required: false
          schema:
            type: integer
            minimum: 1
            maximum: 50
        - name: status
          in: query
          required: false
          schema:
            type: string
            enum: [pending, paid, shipped]
        - name: tags
          in: query
          required: false
          schema:
            type: array
            minItems: 1
            maxItems: 3
            uniqueItems: true
            items:
              type: string
              pattern: "^[a-z]+$"
        - name: X-Tenant-Id
          in: header
          required: true
          schema:
            type: string
            format: uuid
        - name: session_id
          in: cookie
          required: false
          schema:
            type: string
            minLength: 8
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: array
                items:
                  $ref: '#/components/schemas/Order'
    post:
      operationId: createOrder
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Order'
      responses:
        "201":
          description: created
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Order'
  /orders/{order_id}:
    parameters:
      - name: order_id
        in: path
        required: true
        schema:
          type: string
          format: uuid
    get:
      operationId: getOrder
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Order'
        "4XX":
          description: client error
          content:
            application/problem+json:
              schema:
                type: object
                required: [status]
                properties:
                  status: { type: integer }
        default:
          description: fallback
          content:
            application/json:
              schema:
                type: object
                properties:
                  error: { type: string }
components:
  schemas:
    Order:
      type: object
      additionalProperties: false
      required: [id, customerEmail, total, items, secretNote]
      properties:
        id:
          type: string
          readOnly: true
        customerEmail:
          type: string
          format: email
        secretNote:
          type: string
          writeOnly: true
        discount:
          type: number
          minimum: 0
          exclusiveMinimum: true
          maximum: 100
          exclusiveMaximum: true
          multipleOf: 0.5
          nullable: true
        total:
          type: number
          minimum: 0
        coupon:
          type: string
          nullable: true
          minLength: 3
          maxLength: 10
        items:
          type: array
          minItems: 1
          items:
            $ref: '#/components/schemas/OrderItem'
    OrderItem:
      type: object
      additionalProperties: false
      required: [sku, quantity]
      properties:
        sku:
          type: string
          pattern: "^SKU-[0-9]{3}$"
        quantity:
          type: integer
          minimum: 1
"#;

const OPENAPI_31_POLYMORPHIC: &str = r#"
openapi: 3.1.0
info:
  title: Zoo 3.1
  version: "1.0.0"
paths:
  /pets:
    post:
      operationId: registerPet
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Pet'
      responses:
        "201":
          description: created
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Pet'
  /nodes:
    post:
      operationId: createNode
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/TreeNode'
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/TreeNode'
components:
  schemas:
    Pet:
      oneOf:
        - $ref: '#/components/schemas/Cat'
        - $ref: '#/components/schemas/Dog'
      discriminator:
        propertyName: petType
        mapping:
          feline: '#/components/schemas/Cat'
          canine: '#/components/schemas/Dog'
    Cat:
      type: object
      required: [petType, name, livesLeft]
      properties:
        petType:
          const: feline
        name:
          type: [string, "null"]
        livesLeft:
          type: integer
          exclusiveMinimum: 0
          exclusiveMaximum: 10
        score:
          type: [integer, string]
        metadata:
          type: object
          minProperties: 1
          maxProperties: 3
          additionalProperties:
            type: integer
            minimum: 1
        forbiddenTag:
          not:
            const: banned
    Dog:
      type: object
      required: [petType, name, barkVolume]
      properties:
        petType:
          const: canine
        name:
          type: string
        barkVolume:
          type: number
          exclusiveMinimum: 0
          exclusiveMaximum: 120
    TreeNode:
      type: object
      required: [label]
      properties:
        label:
          type: string
          minLength: 1
        children:
          type: array
          items:
            $ref: '#/components/schemas/TreeNode'
    CycleA:
      allOf:
        - $ref: '#/components/schemas/CycleB'
        - type: object
          properties:
            a: { type: string }
    CycleB:
      allOf:
        - $ref: '#/components/schemas/CycleA'
        - type: object
          properties:
            b: { type: integer }
    StrictOneOf:
      oneOf:
        - type: object
          properties:
            x: { type: integer }
        - type: object
          properties:
            y: { type: integer }
    FlexibleAnyOf:
      anyOf:
        - type: object
          properties:
            x: { type: integer }
        - type: object
          properties:
            y: { type: integer }
    EscapedKey:
      type: object
      required: ["a/b~c"]
      properties:
        "a/b~c":
          type: integer
          minimum: 10
    ImplicitDisc:
      oneOf:
        - $ref: '#/components/schemas/Cat'
        - $ref: '#/components/schemas/Dog'
      discriminator:
        propertyName: kind
"#;

const USERS_BACKEND_SPEC: &str = r#"
openapi: 3.0.3
info:
  title: Users API
  version: "1.0.0"
paths:
  /users:
    get:
      operationId: listUsers
      parameters:
        - name: limit
          in: query
          schema:
            type: integer
            minimum: 1
            maximum: 20
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: array
                items:
                  $ref: '#/components/schemas/User'
    post:
      operationId: createUser
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/User'
      responses:
        "201":
          description: created
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/User'
  /users/{user_id}:
    parameters:
      - name: user_id
        in: path
        required: true
        schema:
          type: string
    get:
      operationId: getUser
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/User'
components:
  schemas:
    User:
      type: object
      required: [id, name, password]
      properties:
        id:
          type: string
          readOnly: true
        name:
          type: string
          minLength: 2
        password:
          type: string
          writeOnly: true
          minLength: 6
"#;

fn parse_validator(spec: &str) -> ContractValidator {
    let (table, defects) = parse_openapi(spec).expect("valid OpenAPI spec");
    assert!(defects.is_empty(), "unexpected defects: {defects:?}");
    ContractValidator::new(Arc::new(table))
}

fn json_request(method: &str, path: &str, body: &JsonValue) -> RequestContext {
    let mut ctx = RequestContext::new();
    ctx.method = method.to_string();
    ctx.path = path.to_string();
    ctx.uri = path.to_string();
    ctx.headers
        .insert("Content-Type".to_string(), "application/json".to_string());
    ctx.body = Some(body.to_string());
    ctx
}

fn build_users_backend(mode: ValidationMode) -> (Arc<World>, RestBackend) {
    let world = Arc::new(World::new());
    world
        .configure(
            &WorldSettings {
                seed: Some(42),
                counts: std::iter::once((LeanString::from("User"), 3)).collect(),
                ..WorldSettings::default()
            },
            Path::new("test"),
        )
        .unwrap();
    load_schema(
        USERS_BACKEND_SPEC,
        Path::new("users.openapi.yaml"),
        &world,
        false,
    )
    .unwrap();

    let (table, _) = parse_openapi(USERS_BACKEND_SPEC).unwrap();
    let table = Arc::new(table);
    let behaviour = Behaviour {
        validate: mode,
        ..Behaviour::none()
    };
    let backend = RestBackend::build_with(
        &table,
        &world,
        &ferrimock::profile::DefaultProfile,
        behaviour,
    );
    (world, backend)
}

#[test]
fn builtin_format_validators_cover_all_seven_formats() {
    // uuid
    assert!(validate_format(
        "uuid",
        "550e8400-e29b-41d4-a716-446655440000"
    ));
    assert!(!validate_format("uuid", "not-a-uuid"));

    // email
    assert!(validate_format("email", "alice@example.com"));
    assert!(validate_format("email", "a.b+tag@sub.example.co.uk"));
    assert!(!validate_format("email", "not-an-email"));
    assert!(!validate_format("email", "alice@localhost"));
    assert!(!validate_format("email", "alice..bob@example.com"));
    assert!(!validate_format("email", "@example.com"));
    assert!(!validate_format("email", "alice@example."));

    // date-time (jiff::Timestamp)
    assert!(validate_format("date-time", "2024-03-17T09:41:22Z"));
    assert!(validate_format("date-time", "2024-03-17T09:41:22+02:00"));
    assert!(!validate_format("date-time", "2024-03-17"));
    assert!(!validate_format("date-time", "not-a-timestamp"));

    // date (jiff::civil::Date)
    assert!(validate_format("date", "2024-02-29"));
    assert!(!validate_format("date", "2023-02-29"));
    assert!(!validate_format("date", "2024-02-30"));
    assert!(!validate_format("date", "2024-3-1"));
    assert!(!validate_format("date", "2024-03-17T09:41:22Z"));

    // uri (url::Url)
    assert!(validate_format("uri", "https://example.com/path?x=1"));
    assert!(validate_format("uri", "urn:isbn:0451450523"));
    assert!(!validate_format("uri", "/relative/path"));
    assert!(!validate_format("uri", "not a uri"));

    // ipv4
    assert!(validate_format("ipv4", "192.168.1.1"));
    assert!(!validate_format("ipv4", "999.168.1.1"));
    assert!(!validate_format("ipv4", "::1"));

    // ipv6
    assert!(validate_format("ipv6", "2001:db8::1"));
    assert!(validate_format("ipv6", "::1"));
    assert!(!validate_format("ipv6", "192.168.1.1"));
    assert!(!validate_format("ipv6", "zzzz::1"));

    // unknown formats pass through
    assert!(validate_format("x-custom", "anything"));
}

#[test]
fn openapi_30_strict_request_validation_and_json_pointers() {
    let validator = parse_validator(OPENAPI_30_SHOP);

    // Valid request: readOnly `id` omitted, writeOnly `secretNote` present, nullable `coupon: null`,
    // exclusive bounds satisfied (0 < 12.5 < 100, multipleOf 0.5).
    let valid_body = json!({
        "customerEmail": "buyer@example.com",
        "secretNote": "leave at front door",
        "discount": 12.5,
        "total": 49.99,
        "coupon": null,
        "items": [
            { "sku": "SKU-001", "quantity": 2 },
            { "sku": "SKU-042", "quantity": 1 }
        ]
    });
    let errors = validator
        .validate_operation_request("createOrder", &json_request("POST", "/orders", &valid_body));
    assert!(errors.is_empty(), "expected valid request, got: {errors:?}");

    // Invalid request exercising:
    // - readOnly `id` rejected in request
    // - invalid email format
    // - 3.0 boolean exclusiveMinimum (`discount: 0` fails `> 0`)
    // - additionalProperties: false (`extraField`)
    // - nested array item pointer `/items/1/quantity` (`minimum: 1`)
    // - nested array item pattern `/items/0/sku`
    let bad_body = json!({
        "id": "ord-123",
        "customerEmail": "bad-email",
        "secretNote": "secret",
        "discount": 0,
        "total": 10,
        "extraField": true,
        "items": [
            { "sku": "INVALID", "quantity": 3 },
            { "sku": "SKU-999", "quantity": 0 }
        ]
    });
    let errors = validator
        .validate_operation_request("createOrder", &json_request("POST", "/orders", &bad_body));

    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/id" && e.keyword == "readOnly"),
        "expected readOnly violation on /id: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/customerEmail" && e.keyword == "format"),
        "expected email format violation: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/discount" && e.keyword == "exclusiveMinimum"),
        "expected 3.0 boolean exclusiveMinimum violation: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/extraField" && e.keyword == "additionalProperties"),
        "expected additionalProperties violation: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/items/0/sku" && e.keyword == "pattern"),
        "expected pattern violation at /items/0/sku: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/items/1/quantity" && e.keyword == "minimum"),
        "expected minimum violation at /items/1/quantity: {errors:?}"
    );

    // 3.0 boolean exclusiveMaximum (`discount: 100` fails `< 100`) and `multipleOf: 0.5` (`discount: 10.3`)
    let mut bad_bounds = valid_body.clone();
    bad_bounds["discount"] = json!(100);
    let errors = validator
        .validate_operation_request("createOrder", &json_request("POST", "/orders", &bad_bounds));
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/discount" && e.keyword == "exclusiveMaximum"),
        "expected exclusiveMaximum violation: {errors:?}"
    );

    bad_bounds["discount"] = json!(10.3);
    let errors = validator
        .validate_operation_request("createOrder", &json_request("POST", "/orders", &bad_bounds));
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/discount" && e.keyword == "multipleOf"),
        "expected multipleOf violation: {errors:?}"
    );

    // Non-nullable field rejects null
    let mut bad_null = valid_body;
    bad_null["customerEmail"] = JsonValue::Null;
    let errors = validator
        .validate_operation_request("createOrder", &json_request("POST", "/orders", &bad_null));
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/customerEmail" && e.keyword == "type"),
        "expected non-nullable type violation: {errors:?}"
    );
}

#[test]
fn parameter_validation_covers_path_query_header_and_cookie() {
    let validator = parse_validator(OPENAPI_30_SHOP);

    // Valid query + header + cookie
    let mut ctx = RequestContext::new();
    ctx.method = "GET".to_string();
    ctx.path = "/orders".to_string();
    ctx.uri = "/orders?limit=25&status=paid&tags=alpha&tags=beta".to_string();
    ctx.headers.insert(
        "x-tenant-id".to_string(),
        "550e8400-e29b-41d4-a716-446655440000".to_string(),
    );
    ctx.headers.insert(
        "Cookie".to_string(),
        "session_id=abcdef123456; other=1".to_string(),
    );
    let errors = validator.validate_operation_request("listOrders", &ctx);
    assert!(errors.is_empty(), "expected valid params, got: {errors:?}");

    // Invalid query limit (> 50), invalid status enum, duplicate & bad-pattern array tags,
    // missing required header, short cookie
    let mut bad = RequestContext::new();
    bad.method = "GET".to_string();
    bad.path = "/orders".to_string();
    bad.uri = "/orders?limit=999&status=cancelled&tags=ok&tags=BAD1&tags=ok".to_string();
    bad.headers
        .insert("Cookie".to_string(), "session_id=short".to_string());
    let errors = validator.validate_operation_request("listOrders", &bad);

    assert!(
        errors.iter().any(|e| {
            e.location == ViolationLocation::Query
                && e.pointer == "/limit"
                && e.keyword == "maximum"
        }),
        "expected query /limit maximum violation: {errors:?}"
    );
    assert!(
        errors.iter().any(|e| {
            e.location == ViolationLocation::Query && e.pointer == "/status" && e.keyword == "enum"
        }),
        "expected query /status enum violation: {errors:?}"
    );
    assert!(
        errors.iter().any(|e| {
            e.location == ViolationLocation::Query
                && e.pointer == "/tags"
                && e.keyword == "uniqueItems"
        }),
        "expected query /tags uniqueItems violation: {errors:?}"
    );
    assert!(
        errors.iter().any(|e| {
            e.location == ViolationLocation::Query
                && e.pointer == "/tags/1"
                && e.keyword == "pattern"
        }),
        "expected query /tags/1 pattern violation: {errors:?}"
    );
    assert!(
        errors.iter().any(|e| {
            e.location == ViolationLocation::Header
                && e.pointer == "/X-Tenant-Id"
                && e.keyword == "required"
        }),
        "expected missing required header violation: {errors:?}"
    );
    assert!(
        errors.iter().any(|e| {
            e.location == ViolationLocation::Cookie
                && e.pointer == "/session_id"
                && e.keyword == "minLength"
        }),
        "expected cookie minLength violation: {errors:?}"
    );

    // Invalid path parameter format (`order_id` must be uuid)
    let mut bad_path = RequestContext::new();
    bad_path.method = "GET".to_string();
    bad_path.path = "/orders/not-a-uuid".to_string();
    bad_path
        .captures
        .insert("order_id".to_string(), "not-a-uuid".to_string());
    let errors = validator.validate_operation_request("getOrder", &bad_path);
    assert!(
        errors.iter().any(|e| {
            e.location == ViolationLocation::Path
                && e.pointer == "/order_id"
                && e.keyword == "format"
        }),
        "expected path /order_id uuid violation: {errors:?}"
    );
}

#[test]
fn request_and_response_content_type_status_priority_and_readonly_writeonly() {
    let validator = parse_validator(OPENAPI_30_SHOP);

    // Missing required request body
    let mut empty = RequestContext::new();
    empty.method = "POST".to_string();
    empty.path = "/orders".to_string();
    let errors = validator.validate_operation_request("createOrder", &empty);
    assert!(
        errors
            .iter()
            .any(|e| e.location == ViolationLocation::Body && e.keyword == "required"),
        "expected required body error: {errors:?}"
    );

    // Wrong request Content-Type
    let mut wrong_ct = RequestContext::new();
    wrong_ct.method = "POST".to_string();
    wrong_ct.path = "/orders".to_string();
    wrong_ct
        .headers
        .insert("Content-Type".to_string(), "text/plain".to_string());
    wrong_ct.body = Some("{}".to_string());
    let errors = validator.validate_operation_request("createOrder", &wrong_ct);
    assert!(
        errors
            .iter()
            .any(|e| e.location == ViolationLocation::ContentType && e.keyword == "contentType"),
        "expected request contentType error: {errors:?}"
    );

    // Response validation: readOnly `id` allowed & required; writeOnly `secretNote` rejected!
    let response_with_write_only = json!({
        "id": "ord-1",
        "customerEmail": "buyer@example.com",
        "secretNote": "LEAKED",
        "total": 10.0,
        "items": [{ "sku": "SKU-001", "quantity": 1 }]
    });
    let errors = validator.validate_operation_response(
        "getOrder",
        StatusCode::OK,
        Some("application/json; charset=utf-8"),
        response_with_write_only.to_string().as_bytes(),
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/secretNote" && e.keyword == "writeOnly"),
        "expected writeOnly rejection in response: {errors:?}"
    );

    // Response without writeOnly passes (writeOnly is NOT required in response!)
    let valid_response = json!({
        "id": "ord-1",
        "customerEmail": "buyer@example.com",
        "total": 10.0,
        "items": [{ "sku": "SKU-001", "quantity": 1 }]
    });
    let errors = validator.validate_operation_response(
        "getOrder",
        StatusCode::OK,
        Some("application/json"),
        valid_response.to_string().as_bytes(),
    );
    assert!(
        errors.is_empty(),
        "expected valid response, got: {errors:?}"
    );

    // Response status resolution: Range `4XX` requires `application/problem+json` + `status`
    let errors = validator.validate_operation_response(
        "getOrder",
        StatusCode::NOT_FOUND,
        Some("application/problem+json"),
        br#"{"status":404}"#,
    );
    assert!(errors.is_empty(), "4XX range match should pass: {errors:?}");

    let errors = validator.validate_operation_response(
        "getOrder",
        StatusCode::NOT_FOUND,
        Some("application/json"),
        br#"{"status":404}"#,
    );
    assert!(
        errors
            .iter()
            .any(|e| e.location == ViolationLocation::ContentType && e.keyword == "contentType"),
        "4XX range should enforce application/problem+json: {errors:?}"
    );

    // Response status resolution: `503` falls back to `default`
    let errors = validator.validate_operation_response(
        "getOrder",
        StatusCode::SERVICE_UNAVAILABLE,
        Some("application/json"),
        br#"{"error":"overloaded"}"#,
    );
    assert!(
        errors.is_empty(),
        "default fallback should pass: {errors:?}"
    );

    // Undeclared status on `createOrder` (only declares 201)
    let errors = validator.validate_operation_response(
        "createOrder",
        StatusCode::INTERNAL_SERVER_ERROR,
        Some("application/json"),
        b"{}",
    );
    assert!(
        errors
            .iter()
            .any(|e| e.location == ViolationLocation::Status && e.keyword == "status"),
        "undeclared status should fail: {errors:?}"
    );
}

#[test]
fn openapi_31_features_discriminator_const_types_not_additional_schema_and_cycles() {
    let validator = parse_validator(OPENAPI_31_POLYMORPHIC);

    // Valid Cat via discriminator mapping `feline`, 3.1 `type: ["string", "null"]` (`name: null`),
    // 3.1 multi-type `score: "A+"`, `additionalProperties: { type: integer, minimum: 1 }`,
    // `not: { const: "banned" }`.
    let valid_cat = json!({
        "petType": "feline",
        "name": null,
        "livesLeft": 9,
        "score": "A+",
        "metadata": { "age": 3, "weight": 5 },
        "forbiddenTag": "friendly"
    });
    let errors = validator
        .validate_operation_request("registerPet", &json_request("POST", "/pets", &valid_cat));
    assert!(errors.is_empty(), "expected valid 3.1 cat, got: {errors:?}");

    // Invalid Cat: discriminator pinpoints nested violations!
    // - numeric exclusiveMinimum: 0 (`livesLeft: 0`)
    // - multi-type `score: true` (neither integer nor string)
    // - `additionalProperties` schema fails at `/metadata/bad`
    // - `not: { const: "banned" }` fails at `/forbiddenTag`
    let bad_cat = json!({
        "petType": "feline",
        "name": "Whiskers",
        "livesLeft": 0,
        "score": true,
        "metadata": { "good": 2, "bad": 0 },
        "forbiddenTag": "banned"
    });
    let errors = validator
        .validate_operation_request("registerPet", &json_request("POST", "/pets", &bad_cat));
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/livesLeft" && e.keyword == "exclusiveMinimum"),
        "expected 3.1 numeric exclusiveMinimum: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/score" && e.keyword == "type"),
        "expected multi-type violation on /score: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/metadata/bad" && e.keyword == "minimum"),
        "expected additionalProperties schema violation at /metadata/bad: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/forbiddenTag" && e.keyword == "not"),
        "expected `not` violation at /forbiddenTag: {errors:?}"
    );

    // Unknown discriminator value
    let bad_disc = json!({ "petType": "dragon", "name": "Smaug" });
    let errors = validator
        .validate_operation_request("registerPet", &json_request("POST", "/pets", &bad_disc));
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/petType" && e.keyword == "discriminator"),
        "expected discriminator violation: {errors:?}"
    );

    // Cycle-safe recursive TreeNode ($ref to self across levels)
    let bad_tree = json!({
        "label": "root",
        "children": [
            {
                "label": "child",
                "children": [
                    { "label": "" }
                ]
            }
        ]
    });
    let errors = validator
        .validate_operation_request("createNode", &json_request("POST", "/nodes", &bad_tree));
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/children/0/children/0/label" && e.keyword == "minLength"),
        "expected recursive pointer /children/0/children/0/label: {errors:?}"
    );

    // Cycle-safe mutual allOf cycle (CycleA <-> CycleB) terminates without stack overflow
    let cycle_ref =
        ferrimock::spec::infer::openapi::document::SchemaRef::Named(LeanString::from("CycleA"));
    let errors = validator.validate_value(
        &cycle_ref,
        &json!({ "a": "ok", "b": "not-int" }),
        ValidationDirection::Request,
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/b" && e.keyword == "type"),
        "mutual allOf cycle should still validate fields: {errors:?}"
    );

    // `oneOf` rejects when 2 branches match; `anyOf` accepts when 2 branches match!
    let both_match = json!({ "x": 1, "y": 2 });
    let one_of_ref = ferrimock::spec::infer::openapi::document::SchemaRef::Named(LeanString::from(
        "StrictOneOf",
    ));
    let any_of_ref = ferrimock::spec::infer::openapi::document::SchemaRef::Named(LeanString::from(
        "FlexibleAnyOf",
    ));
    let one_of_errors =
        validator.validate_value(&one_of_ref, &both_match, ValidationDirection::Request);
    assert!(
        one_of_errors.iter().any(|e| e.keyword == "oneOf"),
        "oneOf must fail when 2 branches match: {one_of_errors:?}"
    );
    let any_of_errors =
        validator.validate_value(&any_of_ref, &both_match, ValidationDirection::Request);
    assert!(
        any_of_errors.is_empty(),
        "anyOf must pass when 2 branches match: {any_of_errors:?}"
    );

    // RFC 6901 JSON Pointer escaping (`/` -> `~1`, `~` -> `~0`)
    let escaped_ref =
        ferrimock::spec::infer::openapi::document::SchemaRef::Named(LeanString::from("EscapedKey"));
    let escaped_errors = validator.validate_value(
        &escaped_ref,
        &json!({ "a/b~c": 3 }),
        ValidationDirection::Request,
    );
    assert!(
        escaped_errors
            .iter()
            .any(|e| e.pointer == "/a~1b~0c" && e.keyword == "minimum"),
        "expected RFC 6901 escaped pointer /a~1b~0c: {escaped_errors:?}"
    );

    // Implicit discriminator mapping (`kind: "Dog"` matches named schema `Dog`)
    let implicit_ref = ferrimock::spec::infer::openapi::document::SchemaRef::Named(
        LeanString::from("ImplicitDisc"),
    );
    let implicit_errors = validator.validate_value(
        &implicit_ref,
        &json!({ "kind": "Dog", "petType": "canine", "name": "Rex", "barkVolume": 150 }),
        ValidationDirection::Request,
    );
    assert!(
        implicit_errors
            .iter()
            .any(|e| e.pointer == "/barkVolume" && e.keyword == "exclusiveMaximum"),
        "expected implicit discriminator to pinpoint /barkVolume: {implicit_errors:?}"
    );

    // minProperties / maxProperties enforcement on Cat.metadata (1..=3)
    let too_many_props = json!({
        "petType": "feline",
        "name": "Mittens",
        "livesLeft": 7,
        "metadata": { "a": 1, "b": 2, "c": 3, "d": 4 }
    });
    let errors = validator.validate_operation_request(
        "registerPet",
        &json_request("POST", "/pets", &too_many_props),
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/metadata" && e.keyword == "maxProperties"),
        "expected maxProperties violation: {errors:?}"
    );

    let too_few_props = json!({
        "petType": "feline",
        "name": "Mittens",
        "livesLeft": 7,
        "metadata": {}
    });
    let errors = validator.validate_operation_request(
        "registerPet",
        &json_request("POST", "/pets", &too_few_props),
    );
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/metadata" && e.keyword == "minProperties"),
        "expected minProperties violation: {errors:?}"
    );
}

#[test]
fn openapi_31_ref_siblings_unicode_lengths_and_status_precedence() {
    let spec = r#"
openapi: 3.1.0
info:
  title: Edge Cases 3.1
  version: "1.0.0"
paths:
  /items:
    get:
      operationId: queryItems
      parameters:
        - name: tags
          in: query
          schema:
            type: array
            maxItems: 2
            items: { type: string }
        - name: limit
          in: query
          schema: { type: integer }
      responses:
        "201":
          description: exact
          content:
            application/json:
              schema:
                type: object
                required: [exactOnly]
                properties:
                  exactOnly: { type: boolean }
        "2XX":
          description: range
          content:
            application/json:
              schema:
                type: object
                required: [rangeOnly]
                properties:
                  rangeOnly: { type: string }
        default:
          description: fallback
          content:
            application/json:
              schema:
                type: object
                required: [fallbackOnly]
                properties:
                  fallbackOnly: { type: integer }
    post:
      operationId: createItem
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              properties:
                title:
                  type: string
                  minLength: 2
                  maxLength: 3
                audit:
                  $ref: '#/components/schemas/AuditInfo'
                  readOnly: true
      responses:
        "200":
          description: ok
components:
  schemas:
    AuditInfo:
      type: object
      required: [createdBy]
      properties:
        createdBy: { type: string }
"#;
    let validator = parse_validator(spec);

    // Unicode code-point counting: "🎉🚀" is 2 chars (8 UTF-8 bytes), passes minLength: 2, maxLength: 3.
    let unicode_ok = json_request("POST", "/items", &json!({ "title": "🎉🚀" }));
    assert!(
        validator
            .validate_operation_request("createItem", &unicode_ok)
            .is_empty()
    );

    // 3.1 `$ref` sibling `readOnly: true` rejected on request.
    let ref_sibling_ro = json_request(
        "POST",
        "/items",
        &json!({ "title": "ok", "audit": { "createdBy": "alice" } }),
    );
    let errors = validator.validate_operation_request("createItem", &ref_sibling_ro);
    assert!(
        errors
            .iter()
            .any(|e| e.pointer == "/audit" && e.keyword == "readOnly"),
        "expected readOnly on 3.1 $ref sibling: {errors:?}"
    );

    // Comma-separated query array coercion + invalid integer coercion
    let mut query_ctx = RequestContext::new();
    query_ctx.method = "GET".to_string();
    query_ctx.path = "/items".to_string();
    query_ctx.uri = "/items?tags=a,b,c&limit=notanint".to_string();
    let errors = validator.validate_operation_request("queryItems", &query_ctx);
    assert!(
        errors.iter().any(|e| e.location == ViolationLocation::Query
            && e.pointer == "/tags"
            && e.keyword == "maxItems"),
        "expected comma-separated array maxItems error: {errors:?}"
    );
    assert!(
        errors.iter().any(|e| e.location == ViolationLocation::Query
            && e.pointer == "/limit"
            && e.keyword == "type"),
        "expected invalid integer coercion type error: {errors:?}"
    );

    // Exact (201) -> Range (2XX) -> Default precedence
    assert!(
        validator
            .validate_operation_response(
                "queryItems",
                StatusCode::CREATED,
                Some("application/json"),
                br#"{"exactOnly":true}"#
            )
            .is_empty()
    );
    assert!(
        !validator
            .validate_operation_response(
                "queryItems",
                StatusCode::CREATED,
                Some("application/json"),
                br#"{"rangeOnly":"wrong-branch"}"#
            )
            .is_empty(),
        "201 must match Exact(201), not Range(2XX)"
    );
    assert!(
        validator
            .validate_operation_response(
                "queryItems",
                StatusCode::ACCEPTED,
                Some("application/json"),
                br#"{"rangeOnly":"ok"}"#
            )
            .is_empty(),
        "202 must match Range(2XX)"
    );
    assert!(
        validator
            .validate_operation_response(
                "queryItems",
                StatusCode::BAD_GATEWAY,
                Some("application/json"),
                br#"{"fallbackOnly":42}"#
            )
            .is_empty(),
        "502 must fall back to Default"
    );
}

#[test]
fn behaviour_deserializes_all_five_validation_modes() {
    for (yaml, expected) in [
        ("validate: off", ValidationMode::Off),
        ("validate: strict", ValidationMode::Strict),
        ("validate: warn", ValidationMode::Warn),
        ("validate: request", ValidationMode::Request),
        ("validate: response", ValidationMode::Response),
    ] {
        let parsed: Behaviour = ferrimock::yaml::from_str(yaml).expect("valid behaviour yaml");
        assert_eq!(parsed.validate, expected);
        assert_eq!(parsed.is_none(), expected == ValidationMode::Off);
    }

    let default_behaviour: Behaviour = ferrimock::yaml::from_str("{}").unwrap();
    assert_eq!(default_behaviour.validate, ValidationMode::Request);
    assert!(Behaviour::none().is_none());
}

#[test]
fn all_five_validation_modes_enforced_end_to_end_on_bound_operations() {
    // 1. STRICT mode: invalid request -> 400 RFC 9457, invalid response -> 500 RFC 9457
    {
        let (world, backend) = build_users_backend(ValidationMode::Strict);
        let create_op = backend
            .operations
            .iter()
            .find(|op| op.id == "createUser")
            .unwrap();
        let get_op = backend
            .operations
            .iter()
            .find(|op| op.id == "getUser")
            .unwrap();
        assert!(create_op.reads_headers());

        // Invalid request: sends readOnly `id` and short `name`
        let bad_req = json_request(
            "POST",
            "/users",
            &json!({ "id": "u-1", "name": "A", "password": "secretpassword" }),
        );
        let resp = create_op.answer(&bad_req);
        assert_eq!(resp.status, Some(StatusCode::BAD_REQUEST));
        assert_eq!(
            resp.headers
                .as_ref()
                .and_then(|h| h.get("content-type"))
                .map(String::as_str),
            Some(PROBLEM_JSON_CONTENT_TYPE)
        );
        let problem: JsonValue = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(problem["type"], CONTRACT_VIOLATION_TYPE_URI);
        assert_eq!(problem["status"], 400);
        assert_eq!(problem["operationId"], "createUser");
        assert_eq!(problem["direction"], "request");
        let errs = problem["errors"].as_array().unwrap();
        assert!(
            errs.iter()
                .any(|e| e["pointer"] == "/id" && e["keyword"] == "readOnly"),
            "expected readOnly error in RFC 9457 payload: {problem}"
        );
        assert!(
            errs.iter()
                .any(|e| e["pointer"] == "/name" && e["keyword"] == "minLength"),
            "expected minLength error in RFC 9457 payload: {problem}"
        );
        for err in errs {
            for key in [
                "location", "pointer", "keyword", "message", "expected", "actual",
            ] {
                assert!(
                    err.get(key).is_some(),
                    "missing RFC 9457 error key `{key}`: {err}"
                );
            }
        }

        // Invalid response: store holds a user with writeOnly `password` which `getUser` returns
        let created = world
            .create("User", json!({ "name": "Alice", "password": "topsecret" }))
            .unwrap();
        let uid = created["id"].as_str().unwrap().to_string();
        let mut get_ctx = RequestContext::new();
        get_ctx.method = "GET".to_string();
        get_ctx.path = format!("/users/{uid}");
        get_ctx.captures.insert("user_id".to_string(), uid);

        let resp = get_op.answer(&get_ctx);
        assert_eq!(resp.status, Some(StatusCode::INTERNAL_SERVER_ERROR));
        assert_eq!(
            resp.headers
                .as_ref()
                .and_then(|h| h.get("content-type"))
                .map(String::as_str),
            Some(PROBLEM_JSON_CONTENT_TYPE)
        );
        let problem: JsonValue = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(problem["status"], 500);
        assert_eq!(problem["operationId"], "getUser");
        assert_eq!(problem["direction"], "response");
        assert!(
            problem["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["pointer"] == "/password" && e["keyword"] == "writeOnly"),
            "expected writeOnly response violation: {problem}"
        );

        let recorded = violations_for_world(&world);
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].direction, ValidationDirection::Request);
        assert_eq!(recorded[1].direction, ValidationDirection::Response);
    }

    // 2. WARN mode: passes through, attaches X-Ferrimock-Contract-Warnings, records violations
    {
        let (world, backend) = build_users_backend(ValidationMode::Warn);
        let list_op = backend
            .operations
            .iter()
            .find(|op| op.id == "listUsers")
            .unwrap();

        let mut bad_query = RequestContext::new();
        bad_query.method = "GET".to_string();
        bad_query.path = "/users".to_string();
        bad_query.uri = "/users?limit=999".to_string();
        bad_query
            .query
            .insert("limit".to_string(), "999".to_string());

        let resp = list_op.answer(&bad_query);
        assert_eq!(resp.status, Some(StatusCode::OK));
        let warn_header = resp
            .headers
            .as_ref()
            .and_then(|h| h.get(CONTRACT_WARNINGS_HEADER))
            .expect("warn mode must attach X-Ferrimock-Contract-Warnings");
        assert!(
            warn_header.contains("/limit") && warn_header.contains("maximum"),
            "unexpected warning header: {warn_header}"
        );
        assert!(
            !violations_for_world(&world).is_empty(),
            "warn mode must record violations"
        );
    }

    // 3. REQUEST mode: rejects invalid request (400), allows invalid response through
    {
        let (world, backend) = build_users_backend(ValidationMode::Request);
        let create_op = backend
            .operations
            .iter()
            .find(|op| op.id == "createUser")
            .unwrap();
        let get_op = backend
            .operations
            .iter()
            .find(|op| op.id == "getUser")
            .unwrap();

        let bad_req = json_request("POST", "/users", &json!({ "name": "A" }));
        assert_eq!(
            create_op.answer(&bad_req).status,
            Some(StatusCode::BAD_REQUEST)
        );

        // Undeclared 404 response passes through untouched in `request` mode
        let mut missing_ctx = RequestContext::new();
        missing_ctx.method = "GET".to_string();
        missing_ctx.path = "/users/does-not-exist".to_string();
        missing_ctx
            .captures
            .insert("user_id".to_string(), "does-not-exist".to_string());
        assert_eq!(
            get_op.answer(&missing_ctx).status,
            Some(StatusCode::NOT_FOUND)
        );
        assert_eq!(violations_for_world(&world).len(), 1);
    }

    // 4. RESPONSE mode: allows invalid request through, rejects invalid response (500)
    {
        let (world, backend) = build_users_backend(ValidationMode::Response);
        let list_op = backend
            .operations
            .iter()
            .find(|op| op.id == "listUsers")
            .unwrap();
        let get_op = backend
            .operations
            .iter()
            .find(|op| op.id == "getUser")
            .unwrap();

        // Invalid query `limit=999` is NOT rejected in `response` mode,
        // while `getUser` returning undeclared 404 IS rejected with 500.
        let mut bad_query = RequestContext::new();
        bad_query.method = "GET".to_string();
        bad_query.path = "/users".to_string();
        bad_query.uri = "/users?limit=999".to_string();
        bad_query
            .query
            .insert("limit".to_string(), "999".to_string());
        let list_resp = list_op.answer(&bad_query);
        assert_ne!(list_resp.status, Some(StatusCode::BAD_REQUEST));

        let mut missing_ctx = RequestContext::new();
        missing_ctx.method = "GET".to_string();
        missing_ctx.path = "/users/does-not-exist".to_string();
        missing_ctx
            .captures
            .insert("user_id".to_string(), "does-not-exist".to_string());
        let get_resp = get_op.answer(&missing_ctx);
        assert_eq!(get_resp.status, Some(StatusCode::INTERNAL_SERVER_ERROR));
        let problem: JsonValue = serde_json::from_slice(&get_resp.body).unwrap();
        assert_eq!(problem["direction"], "response");
        assert!(
            violations_for_world(&world)
                .iter()
                .any(|v| v.direction == ValidationDirection::Response)
        );
    }

    // 5. OFF mode: no validation, no warnings, no recorded violations
    {
        let (world, backend) = build_users_backend(ValidationMode::Off);
        let create_op = backend
            .operations
            .iter()
            .find(|op| op.id == "createUser")
            .unwrap();
        assert!(!create_op.reads_headers());

        let bad_req = json_request("POST", "/users", &json!({ "name": "A" }));
        let resp = create_op.answer(&bad_req);
        assert_eq!(resp.status, Some(StatusCode::CREATED));
        assert!(
            resp.headers
                .as_ref()
                .and_then(|h| h.get(CONTRACT_WARNINGS_HEADER))
                .is_none()
        );
        assert!(violations_for_world(&world).is_empty());
        assert_eq!(clear_violations_for_world(&world), 0);
    }
}

#[tokio::test]
async fn contract_violations_api_lists_and_clears_recorded_violations() {
    let registry = Arc::new(MockRegistry::new());
    let world = Arc::clone(registry.world());
    load_schema(
        USERS_BACKEND_SPEC,
        Path::new("users.openapi.yaml"),
        &world,
        false,
    )
    .unwrap();

    let (table, _) = parse_openapi(USERS_BACKEND_SPEC).unwrap();
    let backend = RestBackend::build_with(
        &Arc::new(table),
        &world,
        &ferrimock::profile::DefaultProfile,
        Behaviour {
            validate: ValidationMode::Warn,
            ..Behaviour::none()
        },
    );

    // Trigger a violation against the registry's world
    let list_op = backend
        .operations
        .iter()
        .find(|op| op.id == "listUsers")
        .unwrap();
    let mut bad_query = RequestContext::new();
    bad_query.method = "GET".to_string();
    bad_query.path = "/users".to_string();
    bad_query.uri = "/users?limit=999".to_string();
    bad_query
        .query
        .insert("limit".to_string(), "999".to_string());
    let _ = list_op.answer(&bad_query);

    let matcher = Arc::new(MockMatcher::new((*registry).clone()));
    let state = MockApiState {
        mock: MockState {
            mock_registry: registry,
            mock_matcher: matcher,
            mock_recorder: Arc::new(RwLock::new(None)),
        },
        config: Arc::new(MockApiConfig {
            collections_dir: None,
            recordings_dir: None,
            recording_enabled: false,
        }),
    };

    let app = create_mock_router().with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let url = format!("http://{addr}/__ferrimock/contract/violations");

    // GET /__ferrimock/contract/violations
    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let payload: JsonValue = resp.json().await.unwrap();
    assert!(payload["total"].as_u64().unwrap() >= 1);
    let first = &payload["violations"][0];
    assert_eq!(first["operationId"], "listUsers");
    assert_eq!(first["direction"], "request");
    assert_eq!(first["errors"][0]["pointer"], "/limit");

    // DELETE /__ferrimock/contract/violations
    let resp = client.delete(&url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cleared: JsonValue = resp.json().await.unwrap();
    assert!(cleared["cleared"].as_u64().unwrap() >= 1);
    assert_eq!(cleared["total"], 0);

    // GET after DELETE is empty
    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let after: JsonValue = resp.json().await.unwrap();
    assert_eq!(after["total"], 0);
    assert_eq!(after["violations"].as_array().unwrap().len(), 0);

    server.abort();
}

/// `Note` describes the answer, `NoteInput` only what a client sends.
const NOTES_SPEC: &str = r##"
openapi: 3.0.3
info: { title: Notes, version: "1" }
paths:
  /notes:
    post:
      operationId: createNote
      requestBody:
        content:
          application/json:
            schema: { $ref: "#/components/schemas/Note" }
      responses:
        "201":
          description: created
          content:
            application/json:
              schema: { $ref: "#/components/schemas/Note" }
  /drafts:
    post:
      operationId: createDraft
      requestBody:
        content:
          application/json:
            schema: { $ref: "#/components/schemas/NoteInput" }
      responses:
        "201":
          description: created
          content:
            application/json:
              schema: { $ref: "#/components/schemas/Note" }
components:
  schemas:
    Note:
      type: object
      required: [id, title]
      properties:
        id: { type: string }
        title: { type: string }
    NoteInput:
      type: object
      required: [title]
      properties:
        title: { type: string }
"##;

#[test]
fn the_default_refuses_wrong_requests_and_takes_ordinary_ones() {
    let status = |mode: ValidationMode, path: &str, body: &str, content_type: Option<&str>| {
        let world = Arc::new(World::new());
        load_schema(NOTES_SPEC, Path::new("notes.openapi.yaml"), &world, false).unwrap();
        let (table, _) = parse_openapi(NOTES_SPEC).unwrap();
        let behaviour = Behaviour {
            validate: mode,
            ..Behaviour::default()
        };
        let backend = RestBackend::build_with(
            &Arc::new(table),
            &world,
            &ferrimock::profile::DefaultProfile,
            behaviour,
        );
        let mut ctx = json_request("POST", path, &json!({}));
        ctx.body = Some(body.to_string());
        ctx.headers.clear();
        if let Some(content_type) = content_type {
            ctx.headers
                .insert("Content-Type".to_string(), content_type.to_string());
        }
        let operation = backend.operations.iter().find(|op| op.path == path);
        operation.unwrap().answer(&ctx).status.unwrap().as_u16()
    };
    let json = Some("application/json");
    let titled = r#"{"title":"a"}"#;
    let default = Behaviour::default().validate;

    assert_eq!(status(default, "/notes", titled, json), 201);
    assert_eq!(status(default, "/notes", titled, None), 201);
    assert_eq!(status(default, "/notes", r#"{"title":7}"#, json), 400);
    assert_eq!(status(default, "/notes", "{", json), 400);
    assert_eq!(status(default, "/notes", titled, Some("text/csv")), 400);
    assert_eq!(status(default, "/drafts", "{}", json), 400);

    assert_eq!(status(ValidationMode::Strict, "/notes", titled, json), 400);
    assert_eq!(status(ValidationMode::Strict, "/drafts", titled, None), 400);
}
