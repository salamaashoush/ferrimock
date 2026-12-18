# Ecosystem Integrations (`ferridriver` & `ferricheck`)

Because `ferrimock` (176-crate lean `engine` build) and `ferrimock-verify` (100% pure Rust, `unsafe_code = "deny"`, zero C++/Z3) embed natively with zero Node.js runtime overhead, they serve as the first-class in-process mocking and formal verification backbone inside both **[`ferridriver`](https://salamaashoush.github.io/ferridriver/)** ([GitHub](https://github.com/salamaashoush/ferridriver)) and **[`ferricheck`](https://ferricheck.com/docs)** ([Website](https://ferricheck.com) · [GitHub](https://github.com/salamaashoush/ferricheck)).

> For standalone CLI verification of mock suites, HAR traces, live APIs, MCP servers, and LLM streams, use [`ferrimock check`](/cli/reference#ferrimock-check-alias-chk). [`ferridriver`](https://salamaashoush.github.io/ferridriver/) and [`ferricheck`](https://ferricheck.com/docs) embed `ferrimock` and `ferrimock-verify` directly at their native runtime and gate boundaries.

---

## 1. [`ferridriver`](https://salamaashoush.github.io/ferridriver/) (Rust Browser Automation & Release Gates)

- **Documentation:** [https://salamaashoush.github.io/ferridriver/](https://salamaashoush.github.io/ferridriver/) · **Repository:** [github.com/salamaashoush/ferridriver](https://github.com/salamaashoush/ferridriver)

[`ferridriver`](https://salamaashoush.github.io/ferridriver/) embeds `ferrimock` and `ferrimock-verify` in-process across four layers:

### In-Process Browser Routing (`MockRouter`, `route_mock` & `CanaryOverlay`)

- **`MockRouter`** wraps a `ferrimock::engine::MockRegistry` (`from_directory`, `from_yaml_str`, `from_json_str`, `from_har_file`, `from_registry`) and mounts directly on CDP/WebDriver interception via `page.route_mock(...)` or `context.route_mock(...)` with zero external proxy hop.
- Supports full declarative mocks (HTTP, GraphQL, MCP, AI), network error injection, and `PatchUpstream` request/response rewriting.
- **`CanaryOverlay`** (`router.with_canary_overlay(overlay)`) layers browser-eval mutations — including `DomDriftCanary`, `PromptInjectionCanary`, and HTML/JSON/header overlays — cleanly on top of both mocked and passthrough responses.

### QuickJS Script Runtime (`ferridriver-script`)

- Embeds `ferrimock::scripting::FerrimockExtension` inside `ferridriver`'s QuickJS VM (`ferrijs::Runtime`), letting browser automation scripts import `http`, `graphql`, `mcp`, `ai`, `HttpResponse`, `McpResponse`, `AiResponse`, and `fake` alongside browser commands.
- Exposes `page.routeMock(optionsOrHandlers?, options?)` and `context.routeMock(...)`, which drain JS-registered handlers into an in-process `MockRouter` via `ferrimock::scripting::drain_registered_mocks` and return a live `MockRouteHandleJs`.

### MCP Automation Server (`ferridriver-mcp`)

- Exposes a session-scoped `mock` MCP tool so AI coding agents driving a browser can load and assert in-process mocks dynamically:
  - `load_yaml`, `load_json`, `load_har` — mount or replace mocks directly on the active browser context
  - `clear` — unmount and discard active mocks
  - `stats`, `coverage`, `unmatched` — inspect hit/miss/error/patch/canary counters and coverage
  - `verify` — assert `mock_id` call counts (`expected`, `count`)

### Pre-Flight & Post-Run Browser Gates (`ferridriver-gate`)

`ferridriver-gate` integrates `ferrimock-verify` natively inside browser release gates:

- **`check_mock_router` & `check_mock_router_with_specs`:** Pre-flight formal proofs of an in-process `MockRouter` (routing lattice `V001`–`V004`, OpenAPI/MCP/GraphQL contract soundness, `machines:` / `invariants:`) before executing browser tests.
- **`check_browser_har_trace`:** Post-run formal runtime verification over recorded browser HAR traces (`V060`–`V065`, including cross-origin JWT/cookie exfiltration detection `V062`, contract violations `V060`, and `429` retry storms `V063`).

---

## 2. [`ferricheck`](https://ferricheck.com/docs) (Sandboxed Agent Execution & Verification)

- **Documentation:** [https://ferricheck.com/docs](https://ferricheck.com/docs) · **Website:** [https://ferricheck.com](https://ferricheck.com) · **Repository:** [github.com/salamaashoush/ferricheck](https://github.com/salamaashoush/ferricheck)

[`ferricheck`](https://ferricheck.com/docs) embeds `ferrimock` and `ferrimock-verify` for deterministic, airgapped agent evaluations and native protocol verification:

### Airgapped `EgressMockLayer` (`ferricheck-runner`)

- Embeds `ferrimock` directly inside the sandbox egress proxy (`EgressMockLayer`).
- **In-Process Fulfillment Before Egress:** Matched HTTP, HTTPS, MCP, and AI requests are fulfilled inside the runner **before DNS lookup or secret injection** — real upstream services are never contacted.
- **Selective HTTPS MITM:** Uses `MockRegistry::should_intercept_host` so only mocked hosts are decrypted while allowed external hosts remain blind-tunneled untouched.
- **Fail-Closed Airgap (`with_airgapped(true)`):** Unmatched HTTP requests fail closed with `503` and unmatched HTTPS `CONNECT` / `SOCKS5` tunnels are rejected at the tunnel boundary, incrementing lock-free `airgap_blocks` telemetry counters.
- Supports content-addressed mock packs (YAML, JSON, HAR) and `PatchUpstream` request/response transformations per sandbox job.

### Mock-Pack Upload Gate & Post-Run Trace Verification (`ferricheck-server`)

- **Upload Formal Verification Gate (`POST .../eval-suites/mock-packs`):** Every uploaded YAML, JSON, or HAR mock pack is parsed and formally verified through `ferrimock_verify::Verifier` before being attached to an evaluation suite or dispatched to a runner, returning a structured `MockPackVerificationReport`.
- **Post-Run HAR Trace Verification:** Recorded sandbox egress HAR traces are checked via `ferrimock_verify::check_har_trace` to catch contract drift (`V060`), cross-origin credential leaks (`V062`), and retry storms (`V063`).

### Native Protocol Oracles (`ferricheck-exec`)

`ferricheck-exec` embeds `ferrimock-verify` directly into its native check runners:

- **MCP Conformance (`McpCheckConfig` with `conformance: true`):** Runs `ferrimock-verify`'s MCP `2025-11-25` protocol and tool-poisoning oracle (`MCP-01..09`) natively inside MCP evaluation checks.
- **LLM SSE Wire-Grammar Verification (`LlmCheckConfig` with `verify_sse_grammar: true`):** Validates live streaming LLM responses against `ferrimock-verify`'s exact provider SSE DFAs (`openai_chat`, `openai_responses`, `anthropic`, `gemini` — `AI-01..04`).
