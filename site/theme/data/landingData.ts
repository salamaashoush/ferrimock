export type CodeLanguage =
  | 'yaml'
  | 'typescript'
  | 'rust'
  | 'bash'
  | 'json'
  | 'toml'
  | 'graphql';

export interface InstallMethod {
  id: string;
  label: string;
  command: string;
  note: string;
}

export interface HeroCodeTab {
  id: string;
  label: string;
  filename: string;
  language: CodeLanguage;
  code: string;
  terminalCmd: string;
  terminalLines: Array<{
    text: string;
    tone?: 'pass' | 'muted' | 'accent' | 'danger';
  }>;
}

export interface ProofMetric {
  value: string;
  label: string;
  detail: string;
}

export interface ProtocolCodeTab {
  id: string;
  label: string;
  filename: string;
  language: CodeLanguage;
  code: string;
  cliCommand: string;
}

export interface ProtocolItem {
  id: string;
  eyebrow: string;
  title: string;
  tagline: string;
  description: string;
  highlights: string[];
  codeTabs: ProtocolCodeTab[];
  links: Array<{ label: string; href: string }>;
}

export interface VerifyCase {
  id: 'shadowing' | 'tefsm' | 'taint' | 'mcp-wgl';
  code: string;
  label: string;
  badge: string;
  filename: string;
  language: CodeLanguage;
  sourceCode: string;
  cliCmd: string;
}

export interface RustBenchRow {
  label: string;
  tier: string;
  ns: number;
  display: string;
  throughput: string;
}

export interface MswBenchRow {
  label: string;
  note: string;
  ferriValue: number;
  ferriDisplay: string;
  mswValue: number;
  mswDisplay: string;
  ratioBadge: string;
}

export interface HarBenchRow {
  label: string;
  detail: string;
  metric: string;
  pct: number;
  badge: string;
}

export interface EcosystemCard {
  name: string;
  role: string;
  badge: string;
  summary: string;
  href: string;
  external?: boolean;
}

export const INSTALL_METHODS: InstallMethod[] = [
  {
    id: 'cargo',
    label: 'Cargo CLI',
    command: 'cargo install ferrimock-cli',
    note: 'Single native binary: serve HTTP/GraphQL/MCP/AI mocks, MITM proxy, VCR & ferrimock check.',
  },
  {
    id: 'npm',
    label: 'npm / Node',
    command: 'npm i -D ferrimock @ferrimock/playwright',
    note: 'MSW drop-in setupServer + Playwright page.route() fixtures powered by the Rust NAPI engine.',
  },
  {
    id: 'bun',
    label: 'Bun',
    command: 'bun add -d ferrimock @ferrimock/playwright',
    note: '8–12× faster declarative & template mocking in Bun with zero Node polyfill overhead.',
  },
  {
    id: 'rust',
    label: 'Rust Crate',
    command: 'cargo add ferrimock --no-default-features --features engine',
    note: 'Lean 176-crate embedder footprint for cargo test, Tower/Axum, ferridriver, and ferricheck.',
  },
];

export const HERO_CODE_TABS: HeroCodeTab[] = [
  {
    id: 'yaml',
    label: 'YAML (3-Verb)',
    filename: 'mocks/orders.yaml',
    language: 'yaml',
    code: `# One 3-verb grammar: match.*, response.*, and serve:
world:
  schemas: [./specs/orders.openapi.yaml]
  seed: 42                      # Deterministic stateful CRUD + ETags

mocks:
  - id: orders-api
    serve: rest
    behaviour: { validate: strict, conditional: true }

  - id: get-order-vip
    priority: 100
    match:
      method: GET
      url: "/api/orders/:id"
      headers: { x-tier: "vip" }
    times: 3                    # Wait-free atomic CAS budget
    response:
      status: 200
      body: |
        {
          "id": "{{ captures.id }}",
          "customer": "{{ fake_name() }}",
          "status": "priority_shipped"
        }`,
    terminalCmd: 'ferrimock mock serve ./mocks --port 3100',
    terminalLines: [
      {
        text: '  ✓ Loaded 1 OpenAPI spec (14 routes) + 1 declarative override in 1.8 ms',
        tone: 'pass',
      },
      {
        text: '  ▸ Wait-free ArcSwap router ready · Tier-1 literal match: 101.9 ns (9.8M req/s)',
        tone: 'accent',
      },
      {
        text: '  ▸ Listening on http://127.0.0.1:3100 (hot reload active)',
        tone: 'muted',
      },
    ],
  },
  {
    id: 'ts',
    label: 'TypeScript',
    filename: 'tests/checkout.test.ts',
    language: 'typescript',
    code: `import { setupServer } from 'ferrimock/node';
import { http, HttpResponse, ai, AiResponse } from 'ferrimock';

// Drop-in MSW API + first-class AI & MCP handlers
const server = setupServer(
  http.get('/api/users/:id', ({ params }) =>
    HttpResponse.json({ id: params.id, plan: 'pro' }),
  ),
  ai.openai.chat({ model: 'gpt-4o*' }, () =>
    AiResponse.text('Order #42 is ready for dispatch.', {
      cadence: { ttftMs: 25, tokensPerSec: 120, seed: 7 },
    }),
  ),
);

server.listen({ onUnhandledRequest: 'error' });

// Run formal verification right inside your test suite
const report = server.check();
expect(report.ok).toBe(true);`,
    terminalCmd: 'bun test tests/checkout.test.ts',
    terminalLines: [
      {
        text: '  ✓ checkout streams gpt-4o SSE & verifies routing lattice (4.1 ms)',
        tone: 'pass',
      },
      {
        text: '  ▸ ferrimock/node: 8–12× faster declarative matching vs MSW in Bun',
        tone: 'accent',
      },
      {
        text: '  ▸ 0 shadowed routes · 0 UNSAT guards · 0 invariant violations',
        tone: 'muted',
      },
    ],
  },
  {
    id: 'mcp-ai',
    label: 'MCP + AI SSE',
    filename: 'mocks/agent-stack.yaml',
    language: 'yaml',
    code: `mocks:
  # First-class MCP 2025-11-25 tool call + progress stream
  - id: mcp-deploy
    match:
      mcp:
        tool: deploy_service
        arguments: { env: "staging" }
    response:
      mcp:
        progress:
          - { progress: 50, total: 100, message: "pushing image" }
        structured_content: { release: "v2.14.0", healthy: true }

  # Wire-accurate Anthropic Messages SSE + tool_use
  - id: claude-tool-stream
    match:
      ai:
        protocol: anthropic
        model: "claude-sonnet-4*"
    response:
      ai:
        stream: auto
        tool_calls: [{ name: "deploy_service", arguments: { env: "staging" } }]
        cadence: { ttft: 30ms, tokens_per_sec: 90, seed: 42 }`,
    terminalCmd: 'ferrimock mcp serve ./mocks --stdio',
    terminalLines: [
      {
        text: '  ✓ MCP 2025-11-25 catalog synthesized (tools/list + JSON Schema)',
        tone: 'pass',
      },
      {
        text: '  ▸ Anthropic Messages + OpenAI + Gemini SSE drivers armed',
        tone: 'accent',
      },
      {
        text: '  ▸ Deterministic SplitMix64 token jitter enabled (seed=42)',
        tone: 'muted',
      },
    ],
  },
  {
    id: 'verify',
    label: 'ferrimock check',
    filename: 'terminal — pure-Rust verifier',
    language: 'bash',
    code: `$ ferrimock check ./mocks --export-repro curl

ERROR V002 [routing/shadowing] mocks/users.yaml:18
  Mock "export-users" is 100% shadowed by higher-priority "get-user"
  Witness: GET /api/users/export  →  captured by /api/users/:id (id="export")

ERROR V034 [tefsm/invariant] mocks/orders.yaml:41
  Invariant "shipped-never-cancelled" violated in 3 minimal BFS steps:
    1. POST /orders       body={"total":1}   → state: created
    2. POST /orders/1/ship                   → state: shipped
    3. POST /orders/1/cancel                 → state: cancelled  ← VIOLATION

Reproducer exported → repro-V034.sh (3 curl commands)`,
    terminalCmd: 'ferrimock check ./mocks --strict',
    terminalLines: [
      {
        text: '  ✗ 2 errors proved (V002 shadowing, V034 TEFSM invariant) in 6.4 ms',
        tone: 'danger',
      },
      {
        text: '  ▸ Pure Rust engine (ferrimock-verify) · 0 Z3 / C++ dependencies',
        tone: 'accent',
      },
      {
        text: '  ▸ Self-verified counterexample witnesses exported to ./repro-V034.sh',
        tone: 'muted',
      },
    ],
  },
];

export const PROOF_METRICS: ProofMetric[] = [
  {
    value: '102 ns',
    label: 'Tier-1 Rust Match',
    detail: '9.8M req/s wait-free ArcSwap lookup (27.6 ns fast miss).',
  },
  {
    value: '8–12×',
    label: 'Faster Than MSW',
    detail: '2.5–6.2µs vs 30–50µs in Bun declarative & template suites.',
  },
  {
    value: '4',
    label: 'First-Class Protocols',
    detail: 'HTTP/OpenAPI, GraphQL, MCP 2025-11-25 & AI/LLM SSE streams.',
  },
  {
    value: '0',
    label: 'C++ / Z3 Deps',
    detail: '100% pure-Rust formal verification in ferrimock-verify.',
  },
  {
    value: '176',
    label: 'Lean Embedder Crates',
    detail: 'Minimal engine feature tree built for fast cargo test compiles.',
  },
];

export const PROTOCOL_ITEMS: ProtocolItem[] = [
  {
    id: 'http',
    eyebrow: '01 · HTTP & OpenAPI',
    title: 'HTTP & Wait-Free Routing',
    tagline:
      '3-tier ArcSwap dispatch, OpenAPI serve:, live World CRUD & ETags.',
    description:
      'Literal routes resolve in 101.9 ns with zero locks on the hot path. Mount an OpenAPI 3.x spec via serve: to synthesize a stateful in-memory World with strict RFC 9457 validation, ETags, and conditional If-Match CAS — then layer declarative overrides on top.',
    highlights: [
      '3-tier routing: Tier-1 literal hash (101.9 ns), Radix :param (153.9 ns), and predicate/regex fallback',
      'Spec-driven serve: mounts OpenAPI with strict / warn / request / response validation modes',
      'Wait-free atomic times: budgets, deterministic SplitMix64 chaos, and 150+ Rust fake.* generators',
    ],
    codeTabs: [
      {
        id: 'yaml',
        label: 'YAML',
        filename: 'mocks/billing.yaml',
        language: 'yaml',
        cliCommand: 'ferrimock serve ./mocks --port 3100',
        code: `serve:
  - openapi: ./specs/billing.yaml
    validation: strict
    behaviour:
      etag: true               # Automatic ETag + If-Match 412 CAS
      pagination: cursor
    world: { seed: 7 }

mocks:
  - id: invoice-pdf
    match:
      method: GET
      url: "/api/invoices/:id/pdf"
      headers: { accept: "application/pdf" }
    response:
      status: 200
      fake_pdf:
        title: "Invoice #{{ captures.id }}"
        pages: 2`,
      },
      {
        id: 'ts',
        label: 'TypeScript',
        filename: 'tests/billing.test.ts',
        language: 'typescript',
        cliCommand: 'bun test tests/billing.test.ts',
        code: `import { setupServer } from 'ferrimock/node';
import { http, HttpResponse } from 'ferrimock';

const server = setupServer(
  http.get('https://api.stripe.com/v1/charges/:id', ({ params }) =>
    HttpResponse.json({
      id: params.id,
      amount: 4900,
      status: 'succeeded',
    }),
  ),
);

server.listen({ onUnhandledRequest: 'error' });
const res = await fetch('https://api.stripe.com/v1/charges/ch_99');
expect((await res.json()).status).toBe('succeeded');`,
      },
    ],
    links: [
      { label: 'HTTP & Wait-Free Routing', href: '/protocols/http' },
      {
        label: 'Spec-Driven serve: & World',
        href: '/concepts/serve-and-world',
      },
    ],
  },
  {
    id: 'graphql',
    eyebrow: '02 · GraphQL',
    title: 'GraphQL AST, Batch & APQ',
    tagline:
      'True AST parsing, GET queries, batched arrays, APQ & subscriptions.',
    description:
      'Go beyond fragile string regexes. ferrimock parses GraphQL documents with async-graphql-parser so operation names, variables, aliases, GET requests, Apollo Persisted Queries (APQ), and batched operations match cleanly — or mount an SDL schema directly with serve:.',
    highlights: [
      'Real GraphQL AST matcher: query, mutation, variables, and operationName across POST & GET',
      'Apollo Automatic Persisted Queries (SHA-256 hash cache) & JSON-array batch execution',
      'Spec-driven serve: graphql compiles SDL into a dynamic executable schema backed by World',
    ],
    codeTabs: [
      {
        id: 'yaml',
        label: 'YAML',
        filename: 'mocks/graphql.yaml',
        language: 'yaml',
        cliCommand: 'ferrimock serve ./mocks/graphql.yaml',
        code: `serve:
  - graphql: ./specs/schema.graphql
    path: /graphql
    world: { seed: 12 }

mocks:
  - id: get-project-override
    match:
      graphql:
        operation_type: query
        operation_name: GetProject
        variables: { slug: "ferrimock" }
    response:
      status: 200
      json:
        data:
          project:
            slug: "ferrimock"
            stars: 4200`,
      },
      {
        id: 'ts',
        label: 'TypeScript',
        filename: 'tests/graphql.test.ts',
        language: 'typescript',
        cliCommand: 'bun test tests/graphql.test.ts',
        code: `import { setupServer } from 'ferrimock/node';
import { graphql, HttpResponse } from 'ferrimock';

const api = graphql.link('https://api.example.com/graphql');

const server = setupServer(
  api.query('GetProject', ({ variables }) =>
    HttpResponse.json({
      data: {
        project: { slug: variables.slug, verified: true },
      },
    }),
  ),
);

server.listen();`,
      },
    ],
    links: [
      { label: 'GraphQL Guide', href: '/protocols/graphql' },
      { label: 'YAML 3-Verb Grammar', href: '/guide/yaml-grammar' },
    ],
  },
  {
    id: 'mcp',
    eyebrow: '03 · MCP 2025-11-25',
    title: 'First-Class MCP Protocol',
    tagline:
      'Streamable HTTP & stdio, introspect live servers, progress & elicitation.',
    description:
      'Mock and test agentic toolchains natively. ferrimock implements the MCP 2025-11-25 lifecycle, session IDs, Streamable HTTP SSE resumability, stdio servers, structuredContent, progress notifications, elicitation, sampling, and live server introspection.',
    highlights: [
      'Automatic initialize / tools/list / resources/list catalog synthesized from match.mcp rules',
      'Record any real MCP server into a portable mock manifest via ferrimock mcp introspect',
      'Full SSE progress, logging, server-initiated elicitation/create, and sampling/createMessage',
    ],
    codeTabs: [
      {
        id: 'yaml',
        label: 'YAML',
        filename: 'mocks/mcp-tools.yaml',
        language: 'yaml',
        cliCommand:
          'ferrimock mcp introspect http://localhost:3001/mcp -o mocks/mcp.yaml',
        code: `mocks:
  - id: query-metrics
    match:
      mcp:
        tool: query_metrics
        arguments: { service: "checkout" }
    response:
      mcp:
        description: "Fetch p99 latency & error rate"
        progress:
          - { progress: 1, total: 2, message: "scanning shards" }
        structured_content:
          service: "checkout"
          p99_ms: 14.2
          error_rate: 0.0001`,
      },
      {
        id: 'ts',
        label: 'TypeScript',
        filename: 'tests/agent-mcp.test.ts',
        language: 'typescript',
        cliCommand: 'bun test tests/agent-mcp.test.ts',
        code: `import { setupServer } from 'ferrimock/node';
import { mcp, McpResponse } from 'ferrimock';

const server = setupServer(
  mcp.tool('query_metrics', ({ arguments: args }) =>
    McpResponse.json({
      service: args.service,
      p99_ms: 14.2,
      healthy: true,
    }),
  ),
  mcp.resource('logs://checkout/latest', () =>
    McpResponse.resourceText('INFO checkout healthy\\n', 'text/plain'),
  ),
);

server.listen();`,
      },
    ],
    links: [
      { label: 'MCP 2025-11-25 Guide', href: '/protocols/mcp' },
      { label: 'MCP-01..09 Security Oracles', href: '/verify/mcp-ai-oracles' },
    ],
  },
  {
    id: 'ai',
    eyebrow: '04 · AI / LLM Streaming',
    title: 'Wire-Accurate LLM SSE',
    tagline:
      'OpenAI Chat & Responses, Anthropic Messages, Gemini & deterministic faults.',
    description:
      'Write one provider-agnostic mock and let ferrimock emit wire-accurate JSON or ReadableStream SSE frames for OpenAI Chat, OpenAI Responses, Anthropic Messages, and Google Gemini — complete with thinking blocks, streamed tool_calls, token usage, rate-limit headers, and mid-stream truncation.',
    highlights: [
      'Auto-switches between buffered JSON and SSE frames based on the incoming request stream flag',
      'Deterministic SplitMix64 token cadence: ttft, inter_token, tokens_per_sec, jitter, and chunk_by',
      'Reproducible LLM fault injection: rate_limit_429, overloaded_529, context_length, and stream_abort',
    ],
    codeTabs: [
      {
        id: 'yaml',
        label: 'YAML',
        filename: 'mocks/llm-streams.yaml',
        language: 'yaml',
        cliCommand: 'ferrimock serve ./mocks/llm-streams.yaml',
        code: `mocks:
  - id: openai-support-agent
    match:
      ai:
        protocol: openai_chat
        model: "gpt-4o*"
        prompt: "refund"
    response:
      ai:
        stream: auto
        content: "I've issued refund #rf_9821 to your original card."
        usage: { prompt_tokens: 142, completion_tokens: 18 }
        cadence:
          ttft: 40ms
          tokens_per_sec: 85
          jitter: 5ms
          seed: 42`,
      },
      {
        id: 'ts',
        label: 'TypeScript',
        filename: 'tests/ai-agent.test.ts',
        language: 'typescript',
        cliCommand: 'bun test tests/ai-agent.test.ts',
        code: `import { setupServer } from 'ferrimock/node';
import { ai, AiResponse } from 'ferrimock';

const server = setupServer(
  ai.anthropic.messages({ model: 'claude-sonnet-4*' }, () =>
    AiResponse.toolCall(
      'lookup_order',
      { orderId: 'ord_42' },
      {
        thinking: { text: 'Need to check shipment status first.' },
        cadence: { ttftMs: 20, tokensPerSec: 100, seed: 42 },
      },
    ),
  ),
);

server.listen();`,
      },
    ],
    links: [
      { label: 'AI / LLM Streaming Guide', href: '/protocols/ai-llm' },
      { label: 'LLM SSE Conformance Oracles', href: '/verify/mcp-ai-oracles' },
    ],
  },
];

export const VERIFY_CASES: VerifyCase[] = [
  {
    id: 'shadowing',
    code: 'V002',
    label: 'Shadowed Dead Mock',
    badge: 'SFA Routing Lattice',
    filename: 'mocks/users.yaml',
    language: 'yaml',
    cliCmd: 'ferrimock check mocks/users.yaml',
    sourceCode: `mocks:
  - id: get-user
    priority: 10
    match:
      method: GET
      url: "/api/users/:id"
    response: { status: 200, json: { id: "{{ captures.id }}" } }

  # Unreachable! :id swallows "export" at higher priority
  - id: export-users
    priority: 5
    match:
      method: GET
      url: "/api/users/export"
    response: { status: 200, body: "id,email\\n1,a@b.io" }`,
  },
  {
    id: 'tefsm',
    code: 'V034',
    label: 'TEFSM State Invariant',
    badge: 'Explicit-State BFS',
    filename: 'mocks/orders.yaml',
    language: 'yaml',
    cliCmd: 'ferrimock check mocks/orders.yaml --export-repro curl',
    sourceCode: `machines:
  order:
    initial: draft
    states: [draft, created, shipped, cancelled]
    transitions:
      - { from: draft,   event: create, to: created, guard: "body.total > 0" }
      - { from: created, event: ship,   to: shipped }
      - { from: shipped, event: cancel, to: cancelled } # Bug!

invariants:
  - id: shipped-never-cancelled
    machine: order
    never_transition: { from: shipped, to: cancelled }`,
  },
  {
    id: 'taint',
    code: 'V062',
    label: 'Secret Exfiltration',
    badge: 'Offline --trace RV',
    filename: 'terminal — HAR trace check',
    language: 'bash',
    cliCmd: 'ferrimock check ./mocks --trace session.har',
    sourceCode: `# Scan recorded browser / CI HAR traffic for cross-origin
# secret & PII taint leaks — including Base64, URL-encoded,
# and hex-encoded exfiltration payloads.

ferrimock check ./mocks \\
  --trace artifacts/checkout-session.har \\
  --fail-on error \\
  --format sarif > verify.sarif`,
  },
  {
    id: 'mcp-wgl',
    code: 'MCP-08 / V080',
    label: 'MCP Rug-Pull & WGL',
    badge: 'Oracles & Linearizability',
    filename: 'terminal — Live verification',
    language: 'bash',
    cliCmd:
      'ferrimock check --mcp http://127.0.0.1:3001/mcp --against http://127.0.0.1:8080',
    sourceCode: `# 1. Full MCP 2025-11-25 conformance & security oracle (MCP-01..09)
#    Detects lifecycle bugs, schema drift, tool poisoning & rug-pulls
ferrimock check --mcp http://127.0.0.1:3001/mcp

# 2. Live differential refinement & Wing-Gong-Lowe (WGL)
#    linearizability checker for concurrent If-Match 412 CAS writes
ferrimock check ./mocks --against http://127.0.0.1:8080 --linearizability`,
  },
];

export const VERIFY_STRIP_ITEMS = [
  {
    eyebrow: 'Zero C++ / Zero Z3',
    title: 'Pure-Rust Symbolic Engine',
    description:
      'Compiles cleanly via cargo without libz3 or CMake toolchains. Symbolic Finite Automata (SFA) + schema witness synthesis run in milliseconds.',
  },
  {
    eyebrow: 'Self-Verified Witnesses',
    title: 'Zero False-Positive Proofs',
    description:
      'Every V002 shadowing or V034 state-machine finding is replayed against the real matching engine and exported as runnable curl / Rust / TS reproducers.',
  },
  {
    eyebrow: 'CI-Native Output',
    title: 'SARIF, JSON & In-Test API',
    description:
      'Run ferrimock check in GitHub Actions with SARIF code scanning or call server.check() directly inside Vitest, Bun test, Playwright, and cargo test.',
  },
];

export const RUST_BENCH_ROWS: RustBenchRow[] = [
  {
    label: 'Fast Miss (unknown route)',
    tier: 'Tier 0',
    ns: 27.6,
    display: '27.6 ns',
    throughput: '36.3M req/s',
  },
  {
    label: 'Tier-1 Literal Route',
    tier: 'Tier 1',
    ns: 101.9,
    display: '101.9 ns',
    throughput: '9.8M req/s',
  },
  {
    label: 'Exact Inline JSON',
    tier: 'Tier 1',
    ns: 106.6,
    display: '106.6 ns',
    throughput: '9.4M req/s',
  },
  {
    label: 'Host-Scoped Literal',
    tier: 'Tier 1',
    ns: 114.1,
    display: '114.1 ns',
    throughput: '8.8M req/s',
  },
  {
    label: 'Radix Path Param (:id)',
    tier: 'Tier 1',
    ns: 153.9,
    display: '153.9 ns',
    throughput: '6.5M req/s',
  },
  {
    label: 'Conditional Header + Query',
    tier: 'Tier 1+',
    ns: 261.1,
    display: '261.1 ns',
    throughput: '3.8M req/s',
  },
  {
    label: 'Tier-2 Fast Template',
    tier: 'Tier 2',
    ns: 329.1,
    display: '329.1 ns',
    throughput: '3.0M req/s',
  },
  {
    label: 'Tier-3 Full Tera Engine',
    tier: 'Tier 3',
    ns: 669.9,
    display: '669.9 ns',
    throughput: '1.5M req/s',
  },
];

export const MSW_BENCH_ROWS: MswBenchRow[] = [
  {
    label: 'Declarative Inline JSON',
    note: 'Rust wait-free match + pre-serialized bytes vs MSW JS interceptor',
    ferriValue: 4.3,
    ferriDisplay: '2.5–6.2 µs',
    mswValue: 40.0,
    mswDisplay: '30–50 µs',
    ratioBadge: '8–12× faster',
  },
  {
    label: 'Template + Rust fake.*',
    note: 'Tier-2/3 template + native fake.* vs MSW + @faker-js/faker',
    ferriValue: 4.35,
    ferriDisplay: '3.8–4.9 µs',
    mswValue: 48.0,
    mswDisplay: '36–60 µs',
    ratioBadge: '9.5–12× faster',
  },
  {
    label: 'JS Handler Callback',
    note: 'NAPI FunctionRef fast path for custom TypeScript resolvers',
    ferriValue: 8.5,
    ferriDisplay: '~8.5 µs',
    mswValue: 40.0,
    mswDisplay: '~40 µs',
    ratioBadge: '4.5–5× faster',
  },
  {
    label: 'JS Handler + fake.*',
    note: 'Custom TS resolver paired with native Rust fake data generators',
    ferriValue: 9.2,
    ferriDisplay: '~9.2 µs',
    mswValue: 52.0,
    mswDisplay: '~52 µs',
    ratioBadge: '4.7–6.5× faster',
  },
];

export const HAR_BENCH_ROWS: HarBenchRow[] = [
  {
    label: '5,000 HAR Entries Consolidated',
    detail:
      'Linear O(N) pattern clustering, type detection & template synthesis',
    metric: '10.76 ms',
    pct: 18,
    badge: '465k entries/s',
  },
  {
    label: 'Zero-Copy Wait-Free Swap',
    detail:
      'Hot reload & runtime server.use() swap snapshots atomically via ArcSwap',
    metric: '0 locks',
    pct: 8,
    badge: 'Lock-free read path',
  },
  {
    label: 'Lean Rust Embedder Tree',
    detail:
      'default-features = false, features = ["engine"] skips media & CLI bloat',
    metric: '176 crates',
    pct: 32,
    badge: 'Fast cargo test',
  },
];

export const WHY_TEAMS_SWITCH = [
  {
    title: 'One spec, every runtime',
    detail:
      'Share the exact same YAML mocks, OpenAPI Worlds, and state machines across Rust, Node/Bun, Playwright, and CI proxies.',
  },
  {
    title: 'MSW drop-in, zero rewrite',
    detail:
      'Swap msw / msw/node imports for ferrimock / ferrimock/node and unlock 4.5–12× faster tests plus built-in formal verification.',
  },
  {
    title: 'Catch bugs before CI flakes',
    detail:
      'ferrimock check proves shadowed mocks, UNSAT guards, state-machine invariant breaks, secret leaks, and MCP rug-pulls deterministically.',
  },
  {
    title: 'Built for modern AI & MCP apps',
    detail:
      'First-class OpenAI, Anthropic, Gemini SSE streaming and MCP 2025-11-25 support with zero hand-rolled EventSource hacks.',
  },
  {
    title: 'Pure Rust, single binary',
    detail:
      'Zero JVM (WireMock), zero Z3/C++ toolchain, and embedded QuickJS scripting when you need dynamic handlers without Node.',
  },
];

export const ECOSYSTEM_CARDS: EcosystemCard[] = [
  {
    name: 'ferrimock',
    role: 'Declarative Mocking & Verification',
    badge: 'v0.11.0 · THIS REPO',
    summary:
      '102 ns wait-free HTTP/GraphQL/MCP/AI mock engine, stateful World & timed machines, MSW drop-in SDK, and pure-Rust formal verifier.',
    href: '/guide/quickstart',
  },
  {
    name: 'ferridriver',
    role: 'Rust-Native Browser Automation',
    badge: 'SIBLING · EMBEDS FERRIMOCK',
    summary:
      'Playwright-compatible browser automation across Chromium, Firefox, WebKit, Safari & mobile — embeds ferrimock directly for zero-latency network mocking.',
    href: '/sdk/ecosystem',
  },
  {
    name: 'ferricheck',
    role: 'End-to-End Verification Suite',
    badge: 'SIBLING · FULL-STACK QA',
    summary:
      'Unified verification & testing harness pairing ferrimock contract mocks and formal checks with ferridriver browser journeys.',
    href: '/sdk/ecosystem',
  },
];

export const CLI_QUICK_TABS: Array<{
  id: string;
  label: string;
  filename: string;
  language: CodeLanguage;
  code: string;
}> = [
  {
    id: 'serve',
    label: 'Serve & Proxy',
    filename: 'cli — standalone & VCR proxy',
    language: 'bash',
    code: `# Serve YAML, OpenAPI, GraphQL, MCP & AI mocks with hot reload
ferrimock serve ./mocks --port 3100

# MITM proxy with VCR record-once + automatic HAR consolidation
ferrimock proxy --vcr record-once --output ./mocks/recorded.yaml`,
  },
  {
    id: 'check',
    label: 'Formal Check',
    filename: 'cli — pure-Rust verification',
    language: 'bash',
    code: `# Static SFA routing lattice + TEFSM invariants + curl reproducer
ferrimock check ./mocks --export-repro curl

# Offline HAR trace RV (V062 taint leaks) & live MCP-01..09 oracle
ferrimock check ./mocks --trace session.har
ferrimock check --mcp http://127.0.0.1:3001/mcp`,
  },
  {
    id: 'playwright',
    label: 'Playwright',
    filename: 'tests/checkout.spec.ts',
    language: 'typescript',
    code: `import { test, expect } from '@ferrimock/playwright';

test('renders AI summary from Rust mock', async ({ page, ferrimock }) => {
  await ferrimock.loadMocks('./mocks');
  await page.goto('/orders/42');
  await expect(page.getByText('priority_shipped')).toBeVisible();
});`,
  },
];
