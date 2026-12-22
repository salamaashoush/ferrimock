# Model Context Protocol (MCP 2025-11-25)

MCP is a **first-class peer protocol** in `ferrimock` — on equal footing with REST and GraphQL. You can mock individual tools, resources, and prompts, serve complete MCP `2025-11-25` servers over Streamable HTTP or `stdio`, project OpenAPI 3.0/3.1 specs into MCP tools sharing the live `World`, introspect live MCP servers into portable manifests, and record/consolidate MCP sessions automatically.

## Declarative MCP Matching & Responses

Use `match.mcp` and `response.mcp` inside ordinary YAML mock files (`method` automatically defaults to `POST` when `match.mcp` is present):

```yaml
mocks:
  - id: deploy-tool
    match:
      url: /mcp
      mcp:
        tool: deploy_service       # exact, glob ("deploy_*"), or ~regex ("~^db_")
        arguments:
          env: staging             # dot paths & ~regex supported
    response:
      mcp:
        structuredContent:
          deploymentId: "dep_{{ fake_uuid() }}"
          service: "{{ mcp.arguments.service }}"
          status: "rolled_out"
        logs:
          - level: info
            logger: deployer
            data: "Starting rollout for {{ mcp.arguments.service }}"
        progress:
          - progress: 50
            total: 100
            message: "Warming replicas"
            delay: "50ms"
          - progress: 100
            total: 100
            message: "Complete"

  - id: service-logs-resource
    match:
      url: /mcp
      mcp:
        resource: "logs://service/{name}"   # RFC 6570 URI template
    response:
      mcp:
        mimeType: "text/plain"
        resourceText: "[INFO] service {{ mcp.uri_params.name }} healthy\n"

  - id: incident-prompt
    match:
      url: /mcp
      mcp:
        prompt: incident_brief
    response:
      mcp:
        description: "Incident triage brief"
        messages:
          - role: user
            content:
              type: text
              text: "Triage incident {{ mcp.arguments.incident_id }}"
```

### `match.mcp` Fields

| Field | Matches | Patterns |
|---|---|---|
| Shorthand string | `"*"` (any MCP), method containing `/` (or `"initialize"` / `"ping"`), or bare tool name | Exact, glob, `~regex` |
| `method` | JSON-RPC `method` (e.g. `"tools/call"`, `"resources/*"`, `"~^tasks/"`) | Exact, glob, `~regex` |
| `tool` | `tools/call` `params.name` | Exact, glob, `~regex` |
| `resource` | `resources/read` `params.uri` | Exact, glob, RFC 6570 `{var}`, `~regex` |
| `prompt` | `prompts/get` `params.name` | Exact, glob, `~regex` |
| `arguments` | `params.arguments` (supports dot paths & `~regex`) | Exact / `~regex` |
| `params` | Any field under JSON-RPC `params` | Exact / `~regex` |

### `response.mcp` Fields

- **Tools:** `text` (alias `result`), `content`, `structuredContent` (alias `structured_content`), `isError` (`is_error`), `title`, `description`, `inputSchema`, `outputSchema`
- **Resources:** `resourceText` (`resource_text`), `resourceBlob` (`resource_blob`), `mimeType` (`mime_type`), `uri`
- **Prompts:** `messages`, `description`
- **Errors & Escape Hatch:** `error: { code, message, data }`, `rawResult` (`raw_result`)
- **Streaming & Bidirectional RPCs:** `progress` (alias `progress_steps`), `logs`, `elicitation: { message, requestedSchema, timeout }`, `sampling: { messages, maxTokens, systemPrompt, timeout }`

## Full Spec-Driven MCP Servers (`serve: mcp`)

`serve: mcp` mounts `POST`, `GET`, and `DELETE` on your endpoint URL with full MCP `2025-11-25` protocol behavior (do not pin an HTTP method on `match:` — write `url:` instead):

- **Streamable HTTP Transport:** `Mcp-Session-Id` lifecycle (issuance on `initialize`, `400`/`404` on missing, unknown, or `DELETE`-terminated sessions), `Accept` negotiation, SSE streaming on `POST` and `GET`, and per-session event ring buffer (`event_buffer_size`) with `Last-Event-ID` resumability.
- **Async Tasks (`tasks/*`):** Supports long-running MCP task execution (`tasks/get`, `tasks/result`, `tasks/list`, `tasks/cancel`) and tool `execution: { taskSupport: "optional" | "required" }`.
- **OAuth 2.1 Protected Resource Metadata (RFC 9728):** Configure `auth:` to auto-serve `/.well-known/oauth-protected-resource` and enforce `Authorization: Bearer` with `WWW-Authenticate` challenges.
- **Manifest Auto-Discovery:** Automatically discovers `.mcp.json`, `.mcp.yaml`, or `server.json` manifests beside your collection or listed under `world.schemas`.
- **OpenAPI 3.0/3.1 → MCP Projection Sharing the Live `World`:** Point `serve.schema` at an OpenAPI 3.0/3.1 spec to auto-project REST endpoints into MCP tools backed by the **exact same** seeded `EntityStore` as `serve: rest` and `serve: graphql`.

### Inline Capabilities + Sessions + OAuth 2.1

```yaml
mocks:
  - id: ops-mcp-server
    match:
      url: /mcp
    serve:
      protocol: mcp
      mcp:
        server_name: ops-mcp
        server_version: "1.0.0"
        protocol_version: "2025-11-25"
        instructions: "Operations control plane for staging clusters."
        page_size: 20
        # Browser origins besides loopback; others get HTTP 403
        allowed_origins: ["https://app.example.com"]
        sessions:
          enabled: true
          required: true
          event_buffer_size: 256
        auth:
          resource: "https://mcp.example.com/mcp"
          authorization_servers: ["https://auth.example.com"]
          scopes_supported: ["ops:read", "ops:write"]
          require_bearer: true
          valid_tokens: ["dev-token"]
        tools:
          - name: restart_pod
            description: Restart a Kubernetes pod
            annotations:
              destructiveHint: true
            execution:
              taskSupport: optional
            inputSchema:
              type: object
              required: [pod]
              properties:
                pod: { type: string }
            elicitation:
              message: "Confirm restarting pod?"
              requestedSchema:
                type: object
                required: [confirm]
                properties:
                  confirm: { type: boolean }
            result: "Restarted {{ mcp.arguments.pod }}"
        resources:
          - uri: "status://cluster/health"
            name: cluster-health
            mimeType: "application/json"
            text: '{"healthy":true}'
        resource_templates:
          - uriTemplate: "logs://service/{name}"
            name: service-logs
            mimeType: "text/plain"
        prompts:
          - name: incident_brief
            description: Summarize an active outage
            arguments:
              - name: incident_id
                required: true
            messages:
              - role: user
                content:
                  type: text
                  text: "Summarize incident {{ mcp.arguments.incident_id }}"
```

### OpenAPI 3.0/3.1 → MCP Projection (Shared Live `World`)

```yaml
world:
  schemas:
    - orders.openapi.yaml
  seed: 42

mocks:
  - id: orders-rest
    match:
      url: /v1
    serve: rest

  - id: orders-mcp
    match:
      url: /mcp
    serve:
      protocol: mcp
      schema: orders.openapi.yaml
```

A record created by an agent calling an MCP tool is immediately visible on `GET /v1/orders` (and vice versa). Just like `serve: rest`, `serve: mcp` expands inline and projected capabilities at priority `50`, so any hand-written `match.mcp` mock at priority `100` overrides a single tool cleanly.

## `stdio` Transport, Introspection & Listing (CLI)

Serve the **exact same** YAML or manifest mocks over newline-delimited JSON-RPC 2.0 `stdio` (zero logs on stdout; all diagnostics go strictly to stderr), including bidirectional `elicitation/create` and `sampling/createMessage`:

```bash
# Serve over stdio (drop straight into Claude Desktop, Cursor, or CI agent harnesses)
ferrimock serve mocks/ops-mcp.yaml --stdio
ferrimock serve ./mocks --stdio

# Serve over Streamable HTTP with hot reload and CORS
ferrimock serve mocks/ops-mcp.yaml --port 3006 --watch --cors

# Introspect a live MCP server into a portable .mcp.json or .mcp.yaml manifest
ferrimock mcp introspect http://localhost:8080/mcp -o ops.mcp.json
ferrimock mcp introspect https://mcp.example.com/mcp -o ops.mcp.yaml -H "Authorization: Bearer $TOKEN"
ferrimock mcp introspect http://localhost:8080/mcp -H "X-Tenant: acme"

# List discovered MCP endpoints, tools, resources, resource templates, and prompts
ferrimock mcp list ./mocks
ferrimock mcp list mocks/ops-mcp.yaml -f json
```

## MCP Recording & Automatic Consolidation

When you record live MCP Streamable HTTP traffic via `ferrimock proxy --record` or import a HAR containing MCP exchanges, `ferrimock consolidate` automatically recognizes MCP endpoints:
- Partitions `match.mcp` mocks and ephemeral MCP `GET`/`DELETE` session calls per `(host, path)` endpoint.
- Merges recorded `initialize`, `tools/list`, `resources/list`, `prompts/list`, and parameterized `tools/call` interactions into a single clean `serve: { protocol: mcp, mcp: { ... } }` definition.

```bash
ferrimock consolidate recordings/mcp-session.json -o mocks/ops-mcp.yaml
```

## Programmatic DSLs (JS/TS & Rust)

**TypeScript / Node / Bun (`mcp` & `McpResponse`):**

```ts
import { setupServer } from "ferrimock/node";
import { mcp, McpResponse } from "ferrimock";

const ops = mcp.link("https://mcp.example.com/mcp");

const server = setupServer(
  ops.tool("deploy_service", ({ arguments: args }) =>
    McpResponse.stream(async (stream) => {
      stream.log("info", `Deploying ${args.service}`);
      stream.progress(1, 2, "Uploading image");
      stream.progress(2, 2, "Ready");
      return McpResponse.json({ deployed: true, service: args.service });
    })
  ),
  ops.resource("logs://service/{name}", ({ uri }) =>
    McpResponse.resourceText(uri, "2026-01-01 INFO healthy", "text/plain")
  ),
  ops.prompt("incident_brief", () =>
    McpResponse.prompt([
      { role: "user", content: { type: "text", text: "Summarize outage" } },
    ])
  )
);
```

`McpResponse` builders: `text`, `json`, `content`, `error`, `rpcError`, `resourceText`, `resourceBlob`, `prompt`, `rawResult`, and `stream`.

**Rust (`ferrimock::handler::{mcp, McpResponse}`):**

```rust
use ferrimock::handler::{mcp, McpResponse};

let ops = mcp::link("https://mcp.example.com/mcp");

let tool_mock = ops.tool("lookup_user", |_ctx| async move {
    Ok(McpResponse::json(&serde_json::json!({ "name": "Ada" }))?)
});

let resource_mock = ops.resource("logs://service/{name}", |_ctx| async move {
    Ok(McpResponse::resource_text(
        "logs://service/api",
        "INFO healthy",
        Some("text/plain"),
    ))
});
```

Rust builders: `mcp::link` / `mcp::{tool, tool_regex, resource, prompt, method}` and `McpResponse::{text, json, content, error, rpc_error, resource_text, resource_blob, prompt, raw_result, from_config}`.

## Formal Auditing (`ferrimock check mcp`)

Audit any live Streamable HTTP or `stdio` MCP server against `MCP-01..09` — including `DELETE` session use-after-free, Draft 2020-12 schema fuzzing, static tool-poisoning detection, and dynamic rug-pull detection. See [MCP & AI Oracles](/verify/mcp-ai-oracles).
