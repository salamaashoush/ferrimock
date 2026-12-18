# Rust SDK (`ferrimock` & `ferrimock-verify`)

Embed the wait-free mock engine and pure-Rust formal verification suite directly inside Rust tests, proxies, browser engines, or services — with zero Node.js or C++/Z3 dependencies.

## Dependencies

```toml
[dependencies]
# Lean embedder (176 crates): engine without procedural image/PDF deps
ferrimock = { version = "0.11", default-features = false, features = ["engine"] }

# Or enable protocols/servers as needed:
# ferrimock = { version = "0.11", features = ["engine", "mcp", "spec", "server", "api", "proxy"] }

# Pure-Rust formal verification (unsafe_code = "deny", zero C++/Z3)
ferrimock-verify = "0.11"
```

## Embedding `MockRegistry` & `MockMatcher`

`MockRegistry` loads YAML/JSON/HAR collections and programmatic handlers into a single compiled `ArcSwap` routing snapshot. `MockMatcher` evaluates incoming requests with sub-microsecond latency (`try_match_sync` for synchronous fast-path matching, or async matching for dynamic handlers and streaming):

```rust
use ferrimock::handler::{ai, graphql, http, mcp, AiResponse, HttpResponse, McpResponse};
use ferrimock::prelude::*;

async fn run() -> ferrimock::Result<()> {
    let registry = MockRegistry::new();

    // Load declarative YAML/JSON/HAR files and schemas from disk
    registry.load_from_directory("mocks/").await?;

    // Mix programmatic Rust handlers in the same registry
    registry.add_mock(http::get("/api/users/:id", |ctx| async move {
        let id = ctx.captures.get("id").cloned().unwrap_or_default();
        Ok(HttpResponse::json(&serde_json::json!({ "id": id, "name": "Ada" }))?)
    }));

    registry.add_mock(graphql::query("GetRepo", |ctx| async move {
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
    // Evaluate requests via matcher.match_request(...) or matcher.try_match_sync(...)
    let _ = matcher;
    Ok(())
}
```

### Handler Factories (`ferrimock::handler`)

- `http::{get, post, put, delete, patch, head, options, all}` + `HttpResponse::{json, text, html, empty}`
- `graphql::{query, mutation, operation, query_regex, mutation_regex}`
- `mcp::{tool, tool_regex, resource, prompt, method, link}` + `McpResponse::{text, json, content, error, rpc_error, resource_text, resource_blob, prompt, raw_result, from_config}`
- `ai::{openai_chat, openai_responses, anthropic_messages, gemini_generate, matching}` + `AiResponse::{text, tool_call, tool_calls, thinking, error, stream, from_config}`

## Embedding `ferrimock-verify`

Run formal static proofs, offline HAR trace verification, live MCP/AI protocol audits, and live differential/linearizability checks directly from Rust:

```rust
use ferrimock::engine::MockRegistry;
use ferrimock_verify::{
    AiStreamProtocol, CheckConfig, DiffMode, DifferentialConfig, McpCheckConfig, McpTarget,
    ReproFormat, Verifier, check_against_live, check_ai_endpoint, check_har_trace,
    check_mcp_server, export_repro,
};

async fn verify_suite(registry: &MockRegistry) -> anyhow::Result<()> {
    // 1. Offline static verification (routing lattice, contracts, world, TEFSM, MCP static lint)
    let report = Verifier::new(registry)
        .with_config(CheckConfig::default())
        .with_openapi_str(include_str!("../api.openapi.yaml"))?
        .run();

    if !report.is_ok() {
        let repro = export_repro(&report, ReproFormat::Rust, Some("http://127.0.0.1:3006"));
        anyhow::bail!("Verification failed:\n{}\n\nRepro:\n{}", report.to_text(), repro);
    }

    // 2. Offline HAR trace runtime verification (V060..V065)
    let har_json = std::fs::read_to_string("session.har")?;
    let trace_report = check_har_trace(&har_json, Some(registry), &[], &[], &CheckConfig::default());
    assert!(trace_report.is_ok());

    // 3. Live MCP server audit (MCP-01..09)
    let mcp_report = check_mcp_server(&McpCheckConfig {
        target: McpTarget::Http("http://127.0.0.1:3006/mcp".into()),
        strict: true,
        ..McpCheckConfig::default()
    })
    .await;
    assert!(mcp_report.is_ok());

    // 4. Live LLM SSE stream audit (AI-01..04)
    let ai_report = check_ai_endpoint(
        "http://127.0.0.1:3006/v1/chat/completions",
        AiStreamProtocol::OpenAiChat,
        &[],
        None,
        None,
    )
    .await;
    assert!(ai_report.is_ok());

    // 5. Live differential refinement (read-only Safe mode by default)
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

    Ok(())
}
```
