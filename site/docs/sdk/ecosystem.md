# Ecosystem Integrations (`ferridriver` & `ferricheck`)

Because `ferrimock` (176-crate lean `engine` build) and `ferrimock-verify` (100% pure Rust, zero C++/Z3) embed natively with zero Node.js runtime overhead, they serve as the first-class mocking and verification backbone inside both **`ferridriver`** and **`ferricheck`**.

## 1. `ferridriver` (Rust Browser Automation & Gatekeeping)

`ferridriver` embeds `ferrimock` directly in-process across four layers:

- **In-Process Browser Routing (`page.route_mock` / `context.route_mock`):** Mounts a `ferrimock`-backed `MockRouter` directly on CDP/WebDriver interception with zero proxy hop. Canaries layer cleanly over mocks, and `PatchUpstream` transforms work natively.
- **QuickJS Script Runtime (`ferridriver-script`):** Registers `ferrimock::scripting::FerrimockExtension` inside the embedded script VM so browser scripts can write `const { http, HttpResponse, fake } = await import('ferrimock')` alongside `fetch`.
- **MCP Automation Server (`ferridriver-mcp`):** Exposes browser mocking and verification tools to AI coding agents.
- **Pre-Flight & Post-Run Gates (`ferridriver-gate` & `ferridriver mock check`):**
  - `ferridriver-gate` exposes `check_mock_router`, `check_mock_router_with_specs`, and `check_browser_har_trace` powered directly by `ferrimock-verify`.
  - `ferridriver mock check` runs pre-flight formal proofs on your mock suite and post-run HAR trace runtime verification (`V060..V065`, including cross-origin secret/cookie leak detection `V062`) directly from the CLI.

## 2. `ferricheck` (Sandboxed Agent Execution & Verification)

`ferricheck` uses both `ferrimock` and `ferrimock-verify` for airgapped, deterministic agent testing and contract governance:

- **Airgapped `EgressMockLayer` (`ferricheck-runner`):** Embeds `ferrimock` directly inside the sandbox egress proxy.
  - Matched HTTP/HTTPS/MCP/AI requests are fulfilled **in-process before DNS lookup or secret injection** — upstream servers are never contacted.
  - Selective HTTPS MITM uses `MockRegistry::should_intercept_host` so only mocked hosts are decrypted while allowed external hosts remain untouched.
  - Supports content-addressed mock packs (YAML, JSON, HAR) uploaded and atomically swapped per sandbox job, including `PatchUpstream` request/response transformations.
- **Mock-Pack Upload Gate:** Validates and formally verifies uploaded mock packs via `ferrimock-verify` before attaching them to a runner job.
- **`ferricheck verify` CLI Subcommands:** First-class verification commands powered by `ferrimock-verify`:

```bash
# Formally verify a YAML, JSON, or HAR mock pack (V001/V002, V011, machines/invariants)
ferricheck verify mock-pack mocks.yaml --openapi openapi.yaml

# Audit a live Streamable HTTP MCP server (MCP-01..09, safe read-only default)
ferricheck verify mcp http://127.0.0.1:8080/mcp --strict

# Verify a live streaming LLM endpoint against provider SSE wire-grammar DFAs
ferricheck verify llm https://api.openai.com/v1/responses --protocol openai_responses

# Formal RV over a recorded HAR 1.2/1.3 trace (V060..V065, secret leaks, 429 retry storms)
ferricheck verify trace run.har --openapi openapi.yaml --mocks invariants.yaml

# Live API conformance, OpenAPI contract & Segura metamorphic checks
ferricheck verify api https://api.staging.example.com --openapi openapi.yaml --mode safe
```
