# Rust SDK (`ferrimock` & `ferrimock-verify`)

Embed the wait-free mock engine, declarative profile consolidator, unified fake data/media services, and the verifier in Rust tests, proxies, browser engines or your own CLI.

## Dependencies & Feature Flags

For lean library embedding (browsers, proxies, sandboxes, services), disable default features to skip procedural image/PDF generation (`fake-media` and its embedded 2 MB font):

```toml
[dependencies]
# Lean embedder: engine + MCP + GraphQL without image/PDF deps
ferrimock = { version = "0.13", default-features = false, features = ["engine", "mcp", "graphql"] }

# Pure-Rust formal verification (`unsafe_code = "deny"`, zero C++/Z3)
ferrimock-verify = "0.13"
```

Enable additional features as needed:

| Feature | Default | Description |
|---|---|---|
| `engine` | yes | Matcher, `MockRegistry`, YAML/JSON collections, templates with scalar fake data, state machines |
| `har` | yes | HAR files (`.har`, `.har.gz`, `.har.zip`) and recordings: load, convert, compare, write |
| `consolidator` | yes | Merging recorded requests into patterns, suggestions for unmatched ones. Implies `har` |
| `fake-data` | yes (via `engine`) | Scalar/text/place/distribution fake generators and unified catalogue (zero image/PDF deps) |
| `fake-media` | yes | Procedural PNG/JPEG generation (21 kinds) and multi-page PDF composition (20 presets) |
| `mcp` | yes | First-class MCP protocol kernel (`2026-07-28` and earlier, Streamable HTTP, `stdio`, sessions, OAuth 2.1, manifests) |
| `graphql` | no | GraphQL schema introspection and mock generation |
| `spec` | no | Spec-driven relational Entity `World` (`OpenAPI` + `GraphQL` + `MCP` bindings) |
| `server` | no | Standalone Axum HTTP/SSE/WebSocket mock server with hot reload (`--watch`) |
| `api` | no | Mock management HTTP router (`/__ferrimock/*`) |
| `proxy` | no | Streaming reverse proxy and forward selective HTTPS `CONNECT` MITM proxy + VCR |
| `scripting` | no | JS/TS-scripted handlers on the embedded QuickJS (`ferrijs`) runtime |
| `full` | no | Enable every feature |

## Embedding `MockRegistry` & `MockMatcher`

`MockRegistry` loads YAML, JSON, and HAR archives (`.har`, `.har.gz`, Playwright `.har.zip`) alongside programmatic Rust handlers into a single compiled `ArcSwap` routing snapshot. `MockMatcher` evaluates incoming requests with sub-microsecond latency via `try_match_sync` (wait-free fast path) or `match_request` (async path for dynamic handlers, delays, and streaming):

```rust
use std::path::Path;
use ferrimock::config::{HarLoadOptions, MockCollectionConfig, UrlMatchingMode};
use ferrimock::handler::{ai, graphql, http, mcp, AiResponse, HttpResponse, McpResponse};
use ferrimock::prelude::*;

async fn run() -> ferrimock::Result<()> {
    let registry = MockRegistry::new();

    // 1. Load an entire directory of YAML/JSON/HAR files and schemas
    registry.load_from_directory("mocks/").await?;

    // 2. Load a pre-parsed MockCollectionConfig (avoids double-parsing)
    let collection: MockCollectionConfig =
        ferrimock::yaml::from_str(include_str!("../mocks/orders.yaml"))?;
    registry
        .load_collection(collection, Path::new("mocks/orders.yaml"))
        .await?;

    // 3. Load a plain .har, gzip .har.gz, or Playwright .har.zip with explicit options
    registry
        .load_har_file_with_options(
            "recordings/checkout.har.zip",
            HarLoadOptions {
                url_matching: Some(UrlMatchingMode::HostScoped),
                preserve_latency: false,
                exclude_static_assets: true,
                ..HarLoadOptions::default()
            },
        )
        .await?;

    // 4. Mix programmatic Rust handlers in the same registry
    registry.add_mock(http::get("/api/users/:id", |ctx: RequestContext| async move {
        let id = ctx.captures.get("id").cloned().unwrap_or_default();
        Ok(HttpResponse::json(&serde_json::json!({ "id": id, "name": "Ada" }))?)
    }));

    registry.add_mock(graphql::query("GetRepo", |ctx: RequestContext| async move {
        let name = ctx
            .body_json
            .as_ref()
            .and_then(|v| v.pointer("/variables/name"))
            .and_then(|v| v.as_str())
            .unwrap_or("ferrimock");
        Ok(HttpResponse::json(&serde_json::json!({
            "data": { "repo": { "name": name } }
        }))?)
    }));

    registry.add_mock(mcp::link("https://mcp.example.com/mcp").tool(
        "deploy_service",
        |_ctx| async move {
            Ok(McpResponse::json(&serde_json::json!({ "status": "ok" }))?)
        },
    ));

    registry.add_mock(ai::anthropic_messages(|_ctx| async move {
        Ok(AiResponse::text("Deployment complete."))
    }));

    let matcher = MockMatcher::new(registry);
    // Use `matcher.try_match_sync(&ctx)` for wait-free hits, or `matcher.match_request(ctx).await`
    let _ = matcher;
    Ok(())
}
```

### Handler Factories (`ferrimock::handler`)

- **`http`**: `get`, `post`, `put`, `delete`, `patch`, `head`, `options`, `all` + `HttpResponse::{json, text, html, empty}`
- **`graphql`**: `query`, `mutation`, `operation`, `query_regex`, `mutation_regex`
- **`mcp`**: `tool`, `tool_regex`, `resource`, `prompt`, `method`, `link` + `McpResponse::{text, json, content, error, rpc_error, resource_text, resource_blob, prompt, raw_result, from_config}`
- **`ai`**: `openai_chat`, `openai_responses`, `anthropic_messages`, `gemini_generate`, `matching` + `AiResponse::{text, tool_call, tool_calls, thinking, error, stream, from_config}`

### `HarLoadOptions` & Multi-Origin URL Matching

`HarLoadOptions` (in `ferrimock::config`) controls how `.har`, `.har.gz`, and Playwright `.har.zip` archives are lowered into mocks:

| Field | Default | Description |
|---|---|---|
| `url_matching` | `None` | Explicit `Option<UrlMatchingMode>`: `PathOnly`, `HostScoped` (matches host + path, eliding default `:80`/`:443`), or `FullOrigin` (preserves scheme + authority verbatim). Supersedes `normalize_urls`. |
| `normalize_urls` | `true` | Legacy toggle converting absolute URLs to relative paths when `url_matching` is `None`. |
| `preserve_latency` | `true` | Keep recorded response time as mock `delay`. Set `false` for fast deterministic test suites. |
| `exclude_static_assets` | `true` | Skip `.js`, `.css`, images, fonts, media, and archive assets. |
| `exclude_preflight` / `exclude_redirects` | `true` / `true` | Drop `OPTIONS` preflight and `3xx` redirect entries. |
| `strip_browser_headers` / `strip_sensitive_headers` / `strip_infrastructure_headers` | `true` | Remove browser noise, `Authorization`/`Cookie`/`Set-Cookie`, and proxy/CDN headers (`x-envoy-*`, `date`, `server`, `alt-svc`, etc.). |
| `extra_infrastructure_headers` | `None` | Custom `Option<Arc<dyn HeaderFilter>>` closure (`Fn(&str) -> bool`) for gateway-specific headers. |
| `domain_filter` | `None` | Custom `Option<Arc<dyn DomainFilter>>` closure (`Fn(&str) -> bool`) to whitelist hostnames. |
| `strip_sensitive_query_params` | `true` | Remove `access_token`, `api_key`, `secret`, `password`, `session_id` from query strings. |
| `sequence_repeated_requests` | `true` | Chain repeated requests that returned different answers so that replays follow recorded order. |
| `body_output_dir` / `body_size_threshold` | `None` / `100 KB` | Extract large/binary response bodies to files under `body_output_dir`. |

## Declarative Consolidation Profiles & Pure Services

`ferrimock::profile::DeclarativeProfile` lets you inject API domain knowledge (version literals, custom placeholder rules, semantic field type overrides, download hosts, pagination dialects, and secret redaction) from YAML or JSON without writing a custom Rust trait:

```rust
use std::path::PathBuf;
use ferrimock::profile::DeclarativeProfile;
use ferrimock::services::{consolidate, fake_data, fake_image, fake_pdf};

async fn run_services() -> ferrimock::Result<()> {
    // Parse from YAML or JSON (auto-detected) or load via `DeclarativeProfile::from_file(path).await?`
    let profile = DeclarativeProfile::from_str_auto(
        r#"
name: orders-api
literal_segments: ["2.0", "v2"]
placeholder_rules:
  - after_segment: orders
    placeholder_name: order_id
    id_pattern: "^[0-9]{5,}$"
field_type_overrides:
  doc_ref: uuid
download_hosts: ["dl.example.com"]
pagination_fields: ["next:continuation"]
redact_fields: ["api_secret", "user.ssn"]
redact_replacement: "[REDACTED]"
"#,
    )?;

    // Compile into `Arc<dyn ConsolidationProfile>` when driving `MockConsolidator` directly:
    let _trait_obj = profile.clone().into_profile();

    // Or pass directly into the pure consolidation service:
    let consolidated = consolidate::consolidate_with_request(consolidate::ConsolidateRequest {
        input: "recordings/session.har".into(),
        format: "yaml".into(),
        min_pattern: 3,
        enable_templates: true,
        generalize: false,
        profile: Some(profile),
        profile_path: None,
    })
    .await?;
    println!(
        "Reduced {} -> {} mocks",
        consolidated.mocks_before, consolidated.mocks_after
    );

    // Unified fake data catalogue (always available with `engine`)
    let emails = fake_data::generate(fake_data::FakeDataInput {
        generator: "email".into(),
        count: 5,
        ..Default::default()
    })?;
    let _catalogue = fake_data::list_generators(Some("identity"), None);
    let _ = emails;

    // Procedural images (21 kinds, PNG/JPEG) & PDFs (20 presets) — requires `fake-media` feature
    let images = fake_image::generate_images(&fake_image::FakeImageRequest {
        image_type: "screenshot".into(),
        width: 1280,
        height: 720,
        dark: true,
        image_format: "png".into(),
        count: 2,
        ..Default::default()
    })?;

    let pdfs = fake_pdf::generate_pdfs(&fake_pdf::FakePdfRequest {
        preset: "invoice".into(),
        pages: 2,
        tables: vec!["6x4".into()],
        charts: vec!["bar:8".into()],
        watermark: Some("DRAFT".into()),
        count: 1,
        ..Default::default()
    })?;
    let _ = (images, pdfs);
    Ok(())
}
```

## Embedding `ferrimock-verify`

Everything `ferrimock check` does is a function call. [Formal Verification](/verify/overview) explains what each part can and cannot show:

```rust
use std::time::Duration;
use ferrimock::engine::MockRegistry;
use ferrimock_verify::{
    AiStreamProtocol, CheckConfig, CrudSpec, DiffMode, DifferentialConfig,
    LinearizabilityConfig, LinearizabilityOutcome, McpCheckConfig, ReproFormat, Verifier,
    check_against_live, check_ai_endpoint_with_timeout, check_har_trace,
    check_linearizability, check_mcp_server, export_quint, export_repro,
};

async fn verify_suite(registry: &MockRegistry) -> anyhow::Result<()> {
    // 1. Offline static verification (routing, contract, world, machine, invariant, mcp)
    let report = Verifier::new(registry)
        .with_config(CheckConfig::default())
        .with_openapi_str(include_str!("../api.openapi.yaml"))?
        .run();

    if !report.is_ok() {
        let repro = export_repro(&report, ReproFormat::Rust, Some("http://127.0.0.1:3006"));
        anyhow::bail!(
            "Verification failed:\n{}\n\nRepro:\n{}",
            report.render_text(),
            repro
        );
    }

    // Export declared state machines & invariants as a Quint (.qnt) module
    let _quint_src = export_quint(registry);

    // 2. Offline HAR trace runtime verification (V060..V065, secret/cookie leak detection)
    let har_json = std::fs::read_to_string("session.har")?;
    let trace_report = check_har_trace(&har_json, registry, &[], &[], &CheckConfig::default());
    assert!(trace_report.is_ok());

    // 3. Live MCP server audit (Streamable HTTP or stdio via `McpCheckConfig::stdio`)
    let mut mcp_cfg = McpCheckConfig::http("http://127.0.0.1:3006/mcp");
    mcp_cfg.strict = true;
    let mcp_report = check_mcp_server(&mcp_cfg).await;
    assert!(mcp_report.is_ok());

    // 4. Live LLM streaming SSE DFA audit (AI-01..04)
    let body = serde_json::json!({
        "model": "gpt-4o-mini",
        "stream": true,
        "messages": [{ "role": "user", "content": "Say hello." }]
    });
    let ai_report = check_ai_endpoint_with_timeout(
        "http://127.0.0.1:3006/v1/chat/completions",
        AiStreamProtocol::OpenAiChat,
        &[],
        body,
        &Default::default(),
        Duration::from_secs(30),
    )
    .await;
    assert!(ai_report.is_ok());

    // 5. Live differential refinement (read-only Safe mode by default, or Sandbox + concurrency)
    let diff_report = check_against_live(
        registry,
        &[],
        &DifferentialConfig {
            target_url: "http://127.0.0.1:8080".into(),
            mode: DiffMode::Safe,
            ..DifferentialConfig::default()
        },
        &CheckConfig::default(),
    )
    .await;
    assert!(diff_report.is_ok());

    // 6. Direct WGL linearizability check over recorded concurrent operations
    let outcome = check_linearizability(
        &CrudSpec,
        &[], // slice of TimedOp<CrudOp, CrudResult>
        &LinearizabilityConfig::default(),
    );
    assert!(matches!(outcome, LinearizabilityOutcome::Linearizable { .. }));

    Ok(())
}
```

`CheckReport` exposes four built-in serializers: `report.render_text()`, `report.to_json()`, `report.to_sarif_json()` (SARIF 2.1.0), and `report.to_junit_xml()`.

## QuickJS Embedder Bridge (`scripting` feature)

If your Rust application already runs an embedded QuickJS VM via `ferrijs::Runtime` (such as `ferridriver-script`), register `FerrimockExtension` so scripts can import `http`, `graphql`, `mcp`, `ai`, `HttpResponse`, `McpResponse`, `AiResponse`, `fake`, `world`, and `machine` directly inside your VM without spawning a second runtime:

```rust
use ferrimock::engine::MockRegistry;
use ferrimock::scripting::{
    FerrimockExtension, clear_registered_mocks, drain_registered_mocks,
};

// 1. Register `FerrimockExtension` when building your `ferrijs::Runtime`.
// 2. After evaluating user JS that calls `http.get(...)`, `mcp.tool(...)`, or `ai.openai.chat(...)`:
//    drain registered handlers into your `MockRegistry` (also binds `machine` and `world` of `ctx` to the registry).
fn attach_script_mocks(
    ctx: &rquickjs::Ctx<'_>,
    vm: ferrijs::VmHandle,
    registry: &MockRegistry,
) -> ferrimock::Result<usize> {
    drain_registered_mocks(ctx, vm, registry)
}

// 3. Between test cases when reusing one VM, release old handler closures:
fn reset_script_mocks(ctx: &rquickjs::Ctx<'_>) -> ferrimock::Result<()> {
    clear_registered_mocks(ctx)
}
```

### One world for each browser context

From version 0.14. `world` in a script is the records of a registry: `drain_registered_mocks` binds the realm to the world of the first registry it fills, and `bind_world(ctx, world)` does it before a script runs. Use `MockRegistry::isolated()`, or two of them share the world of the process.

`clear_registered_mocks` lets go of the registry's world, so that the next test in a reused realm gets its own. A world you chose with `bind_world` stays.

A realm has one global `world` and one `machine`. If it serves several registries, such as one for each browser context, put objects of their own on what stands for each:

```rust
use ferrimock::engine::MockRegistry;
use ferrimock::scripting::{machine_object, world_object};

fn describe_context<'js>(
    ctx: &rquickjs::Ctx<'js>,
    context: &rquickjs::Object<'js>,
    registry: &MockRegistry,
) -> rquickjs::Result<()> {
    // context.world.list("User"), context.machine.state("order", "42")
    context.set("world", world_object(ctx, registry.world().clone())?)?;
    context.set("machine", machine_object(ctx, registry.machines().clone())?)
}
```

A guard set with `context.machine.guard(...)` is for the machines of that context only. `world.define` needs the `spec` feature beside `scripting`.

## Embedding the Commands (`ferrimock-ops`)

A tool with a command line of its own calls the operations behind `ferrimock` as functions. They take plain structs and return their results. Nothing prints or exits, and `clap` is not a dependency.

```toml
[dependencies]
# Without scripts in JavaScript and TypeScript, and without `check`
ferrimock-ops = { version = "0.15", default-features = false, features = ["server", "spec", "graphql", "fake-media"] }
```

```rust
for mock in ferrimock_ops::list_mocks(Path::new("mocks"), None).await? {
    println!("{} {:?} {}", mock.id, mock.url_patterns, mock.status);
}
```

- **Mocks**: `list_mocks`, `show_mock`, `create_mock`, `format_mocks`, `validate`, `probe` (which mock answers a request), `MockServer::bind` and `run`.
- **Recordings**: `import_har`, `export_har`, `consolidate`, `list_recordings`.
- **`check`**: `run_check(&CheckOptions)`, `run_check_mcp`, `run_check_ai`, `run_check_conformance`, `export_quint`, `render_report`.
- **`fake`**: `generate_values`, `list_generators`, `generate_images`, `generate_pdfs`, `generate_file`, `render`.

| Feature | Without it |
|---|---|
| `scripting` | No mocks in `.js` and `.ts` files, and no JavaScript runtime or bundler in the binary |
| `server` | No `MockServer` and no `fake::router` |
| `spec` | No `serve:` mocks and no world from schemas |
| `graphql` | No reading of GraphQL schemas |
| `fake-media` | No images, PDFs and other files |
| `uploads` | No `serve: uploads` |
| `verify` | No `check` |

All are on by default. A file that needs a feature which is off is an error that names both. Cargo adds up the features of a crate over the whole build, so leave a feature out wherever you depend on `ferrimock` too.

`ferrimock-cli` has the features `scripting`, `proxy`, `spec`, `graphql`, `fake-media` and `verify`. The functions in `ferrimock_cli::ops` do the same as these and print the result as the command does.
