import { Link } from '@rspress/core/theme';
import { useState } from 'react';
import { CodeView } from './CodeView';

type LocalCodeLanguage =
  | 'yaml'
  | 'typescript'
  | 'rust'
  | 'bash'
  | 'json'
  | 'toml'
  | 'graphql';

type ProtocolId = 'http' | 'graphql' | 'mcp' | 'ai';
type LangTabId = 'yaml' | 'ts' | 'rust';

interface ProtocolCodeTab {
  id: LangTabId;
  label: string;
  filename: string;
  language: LocalCodeLanguage;
  cliCommand: string;
  code: string;
}

interface ProtocolItem {
  id: ProtocolId;
  index: string;
  tabLabel: string;
  eyebrow: string;
  badge: string;
  title: string;
  tagline: string;
  description: string;
  capabilityChips: string[];
  highlights: string[];
  links: Array<{ label: string; href: string }>;
  codeTabs: ProtocolCodeTab[];
}

const PROTOCOL_ITEMS: ProtocolItem[] = [
  {
    id: 'http',
    index: '01',
    tabLabel: '01 HTTP & OpenAPI',
    eyebrow: '01 · REST · SSE · WebSockets',
    badge: 'OpenAPI 3.0 / 3.1 + World',
    title: 'HTTP, OpenAPI & Streaming',
    tagline: 'Wait-free 3-tier routing, serve: rest, RFC 6902 patch, SSE & WS',
    description:
      'Serve stateful CRUD, pagination, ETags, and strict request validation directly from OpenAPI 3.0/3.1 schemas — or override individual routes with JSONPath matchers, upstream patches, SSE streams, and WebSockets.',
    capabilityChips: [
      'O(1) ArcSwap Router',
      'serve: rest',
      'RFC 6902 patch:',
      'sse: & ws:',
    ],
    highlights: [
      'Wait-free 3-tier routing: O(1) exact hash, matchit :id radix tree, and precedence-ordered RegexSet.',
      'serve: rest auto-seeds a deterministic relational World with ETag CAS, soft deletes, and pagination.',
      'PatchUpstream mode (patch:) mutates live upstream responses via RFC 6902 JSON Patch or JSONPath.',
      'Declarative sse: event scripts with keep-alive pings and stateful ws: connect/message actions.',
    ],
    links: [
      { label: 'HTTP, SSE & WebSockets guide', href: '/protocols/http' },
      { label: 'serve: & shared World', href: '/concepts/serve-and-world' },
    ],
    codeTabs: [
      {
        id: 'yaml',
        label: 'YAML',
        filename: 'mocks/orders-api.yaml',
        language: 'yaml',
        cliCommand:
          'ferrimock serve mocks/orders-api.yaml --port 3006 --watch',
        code: `world:
  schemas:
    - ./orders.openapi.yaml
  seed: 42
  counts: { Order: 50, User: 20 }

mocks:
  # Auto-serve full OpenAPI CRUD + ETags against the live World (prio 50)
  - id: orders-rest-world
    match: { url: "/api" }
    serve: rest

  # Override a single high-priority route with header & JSONPath matching
  - id: create-express-order
    priority: 120
    match:
      POST: /api/orders
      headers: { x-tenant: "?" }
      body: { "$.shipping.tier": "express" }
    response:
      status: 201
      template: |
        {
          "id": {{ ("ord_" ~ fake_uuid()) | json_encode }},
          "priority": "express",
          "accepted": true
        }`,
      },
      {
        id: 'ts',
        label: 'TypeScript',
        filename: 'tests/orders.test.ts',
        language: 'typescript',
        cliCommand: 'npx vitest run tests/orders.test.ts',
        code: `import { setupServer } from "ferrimock/node";
import { http, HttpResponse, fake } from "ferrimock";

export const server = setupServer(
  http.get("https://api.acme.dev/api/users/:id", ({ params }) =>
    HttpResponse.json({
      id: params.id,
      name: fake.name(),
      email: fake.email(),
    }),
  ),
  http.post("https://api.acme.dev/api/orders", async ({ request }) => {
    const body = await request.json();
    return HttpResponse.json(
      { id: \`ord_\${fake.uuid()}\`, ...body, accepted: true },
      { status: 201, headers: { etag: '"v1"' } },
    );
  }),
);

server.listen({ onUnhandledRequest: "error" });`,
      },
      {
        id: 'rust',
        label: 'Rust',
        filename: 'src/mock_http.rs',
        language: 'rust',
        cliCommand: 'cargo test --test orders_mock',
        code: `use ferrimock::handler::{http, HttpResponse};
use ferrimock::prelude::*;

pub async fn build_registry() -> ferrimock::Result<MockRegistry> {
    let registry = MockRegistry::new();
    registry.load_from_directory("mocks/").await?;

    registry.add_mock(http::get("/api/users/:id", |ctx| async move {
        let id = ctx.captures.get("id").cloned().unwrap_or_default();
        Ok(HttpResponse::json(&serde_json::json!({
            "id": id,
            "name": "Ada Lovelace",
            "active": true
        }))?)
    }));

    Ok(registry)
}`,
      },
    ],
  },
  {
    id: 'graphql',
    index: '02',
    tabLabel: '02 GraphQL',
    eyebrow: '02 · AST · APQ · Subscriptions',
    badge: 'async-graphql-parser AST',
    title: 'Spec-Driven & AST GraphQL',
    tagline:
      'Real AST matching, serve: graphql, APQ & live WS/SSE subscriptions',
    description:
      'Every query document is parsed into a real GraphQL AST — handling fragments, aliases, GraphQL-over-GET, JSON array batching, Apollo APQ digests, and live subscriptions backed by the exact same Entity World as REST and MCP.',
    capabilityChips: [
      'Real AST Matcher',
      'serve: graphql',
      'Apollo APQ & Batch',
      'WS & SSE Subscriptions',
    ],
    highlights: [
      'Parsed with async-graphql-parser — comments, aliases, fragments, variables, and __schema introspection.',
      'serve: graphql executes queries & mutations live against the shared relational World.',
      'GraphQL-over-GET (rejecting mutations with 405), JSON array batching, and SHA-256 APQ cache.',
      'Writes to the shared EntityStore broadcast live updates to graphql-transport-ws & graphql-sse clients.',
    ],
    links: [
      { label: 'GraphQL protocol guide', href: '/protocols/graphql' },
      { label: 'serve: & shared World', href: '/concepts/serve-and-world' },
    ],
    codeTabs: [
      {
        id: 'yaml',
        label: 'YAML',
        filename: 'mocks/filestore-graphql.yaml',
        language: 'yaml',
        cliCommand:
          'ferrimock serve mocks/filestore-graphql.yaml --port 3006',
        code: `world:
  schemas:
    - ./filestore.graphql
  seed: 42
  counts: { User: 25, Folder: 100 }

mocks:
  # Execute SDL queries, mutations & subscriptions against the live World
  - id: filestore-graphql
    match: { url: "/graphql" }
    serve: graphql

  # Override one specific AST operation + variable filter (prio 120)
  - id: get-vip-user
    priority: 120
    match:
      POST: /graphql
      graphql:
        query: GetUser
        variables: { id: "u_42" }
    response:
      json:
        data:
          user: { id: "u_42", name: "Ada Lovelace", plan: "enterprise" }`,
      },
      {
        id: 'ts',
        label: 'TypeScript',
        filename: 'tests/graphql.test.ts',
        language: 'typescript',
        cliCommand: 'npx vitest run tests/graphql.test.ts',
        code: `import { setupServer } from "ferrimock/node";
import { graphql, HttpResponse } from "ferrimock";

const api = graphql.link("https://api.acme.dev/graphql");

export const server = setupServer(
  api.query("GetUser", ({ variables }) =>
    HttpResponse.json({
      data: {
        user: { id: variables.id, name: "Ada Lovelace", role: "admin" },
      },
    }),
  ),
  api.mutation(/^Delete/, () =>
    HttpResponse.json({
      errors: [{ message: "Forbidden in read-only sandbox" }],
    }),
  ),
);`,
      },
      {
        id: 'rust',
        label: 'Rust',
        filename: 'src/mock_graphql.rs',
        language: 'rust',
        cliCommand: 'cargo test --test graphql_mock',
        code: `use ferrimock::handler::{graphql, HttpResponse};
use ferrimock::prelude::*;

pub fn register_graphql_mocks(registry: &MockRegistry) {
    registry.add_mock(graphql::query("GetUser", |ctx| async move {
        let id = ctx
            .body_json
            .as_ref()
            .and_then(|v| v.pointer("/variables/id"))
            .and_then(|v| v.as_str())
            .unwrap_or("u_42");

        Ok(HttpResponse::json(&serde_json::json!({
            "data": { "user": { "id": id, "name": "Ada Lovelace" } }
        }))?)
    }));
}`,
      },
    ],
  },
  {
    id: 'mcp',
    index: '03',
    tabLabel: '03 MCP 2025-11-25',
    eyebrow: '03 · Streamable HTTP · stdio',
    badge: 'MCP 2025-11-25 Spec',
    title: 'Model Context Protocol (MCP)',
    tagline: 'Tools, RFC 6570 resources, prompts, SSE resumability & OAuth 2.1',
    description:
      'First-class peer to REST and GraphQL. Mock individual tools, resources, and prompts with structuredContent, progress, logs, elicitation, and sampling — or serve full MCP 2025-11-25 servers over Streamable HTTP or stdio.',
    capabilityChips: [
      'Streamable HTTP & stdio',
      'Last-Event-ID Replay',
      'Elicitation & Tasks',
      'OAuth 2.1 RFC 9728',
    ],
    highlights: [
      'Declarative match.mcp & response.mcp for tools, RFC 6570 resource URI templates, and prompts.',
      'Full Streamable HTTP session lifecycle (Mcp-Session-Id, DELETE UAF safety, Last-Event-ID SSE buffer).',
      'Bidirectional progress, logs, elicitation/create, sampling/createMessage, and async tasks/*.',
      'Auto-projects OpenAPI specs into MCP tools sharing the live Entity World + stdio drop-in CLI.',
    ],
    links: [
      { label: 'MCP 2025-11-25 guide', href: '/protocols/mcp' },
      { label: 'MCP-01..09 live oracle', href: '/verify/mcp-ai-oracles' },
    ],
    codeTabs: [
      {
        id: 'yaml',
        label: 'YAML',
        filename: 'mocks/ops-mcp.yaml',
        language: 'yaml',
        cliCommand: 'ferrimock serve mocks/ops-mcp.yaml --stdio',
        code: `world:
  schemas:
    - ./orders.openapi.yaml    # Projected into MCP tools sharing World
    - ./ops.mcp.json
  seed: 42

mocks:
  - id: ops-mcp-server
    match: { url: "/mcp" }
    serve: mcp

  - id: deploy-tool-override
    priority: 120
    match:
      method: POST
      url: "/mcp"
      mcp:
        tool: deploy_service
        arguments: { env: staging }
    response:
      mcp:
        structuredContent:
          deploymentId: "dep_{{ fake_uuid() }}"
          service: "{{ mcp.arguments.service }}"
          status: "rolled_out"
        progress:
          - { progress: 50, total: 100, message: "Warming replicas", delay: "40ms" }
          - { progress: 100, total: 100, message: "Rollout healthy" }`,
      },
      {
        id: 'ts',
        label: 'TypeScript',
        filename: 'tests/mcp-agent.test.ts',
        language: 'typescript',
        cliCommand: 'npx vitest run tests/mcp-agent.test.ts',
        code: `import { setupServer } from "ferrimock/node";
import { mcp, McpResponse } from "ferrimock";

const ops = mcp.link("https://mcp.acme.dev/mcp");

export const server = setupServer(
  ops.tool("deploy_service", ({ arguments: args }) =>
    McpResponse.stream(async (stream) => {
      stream.log("info", \`Deploying \${args.service} to \${args.env}\`);
      stream.progress(1, 2, "Warming replicas");
      stream.progress(2, 2, "Complete");
      return McpResponse.json({
        service: args.service,
        status: "rolled_out",
      });
    }),
  ),
  ops.resource("logs://service/{name}", ({ uri }) =>
    McpResponse.resourceText(uri, "[INFO] all replicas healthy\\n", "text/plain"),
  ),
);`,
      },
      {
        id: 'rust',
        label: 'Rust',
        filename: 'src/mock_mcp.rs',
        language: 'rust',
        cliCommand: 'cargo test --test mcp_tools',
        code: `use ferrimock::handler::{mcp, McpResponse};
use ferrimock::prelude::*;

pub fn register_mcp_mocks(registry: &MockRegistry) {
    registry.add_mock(
        mcp::link("https://mcp.acme.dev/mcp").tool(
            "deploy_service",
            |_ctx| async move {
                Ok(McpResponse::json(&serde_json::json!({
                    "status": "rolled_out",
                    "replicas": 3
                }))?)
            },
        ),
    );
}`,
      },
    ],
  },
  {
    id: 'ai',
    index: '04',
    tabLabel: '04 AI / LLM SSE',
    eyebrow: '04 · OpenAI · Anthropic · Gemini',
    badge: '4 Native Wire Formats',
    title: 'Deterministic AI & LLM Streams',
    tagline: 'Tool-call loops, SplitMix64 token cadence & mid-stream faults',
    description:
      'Speak wire-accurate buffered JSON and live SSE token streams for OpenAI Chat, OpenAI Responses, Anthropic Messages, and Google Gemini from one concise definition — with seeded timing jitter and provider-native faults.',
    capabilityChips: [
      '4 Provider Wire DFAs',
      'SplitMix64 Cadence',
      'Multi-Turn Tool Loops',
      'Mid-Stream Faults',
    ],
    highlights: [
      'Native wire formats for OpenAI Chat, OpenAI Responses (stateful previous_response_id), Anthropic & Gemini.',
      'Deterministic SplitMix64 cadence (ttft, tokens_per_sec, jitter, seed, chunk_by) reproduces exact timings.',
      'Multi-turn agent routing via prompt, system, has_tool_result, tool_result, and reasoning blocks.',
      'Probabilistic fault: injection (rate_limit 429, overloaded 529, mid_stream_error, abort after_tokens).',
    ],
    links: [
      { label: 'AI & LLM streaming guide', href: '/protocols/ai-llm' },
      { label: 'AI-01..04 SSE DFA oracles', href: '/verify/mcp-ai-oracles' },
    ],
    codeTabs: [
      {
        id: 'yaml',
        label: 'YAML',
        filename: 'mocks/agent-llm.yaml',
        language: 'yaml',
        cliCommand: 'ferrimock serve mocks/agent-llm.yaml --port 3006',
        code: `mocks:
  # Turn 1: Emit thinking + streamed tool_call with deterministic cadence
  - id: anthropic-turn-1-tool
    priority: 120
    match:
      method: POST
      url: "/v1/messages"
      ai:
        protocol: anthropic
        model: "claude-*"
        prompt: "weather"
        has_tool_result: false
    response:
      ai:
        stream: auto
        reasoning: "Need live weather tool output before answering."
        tool_calls:
          - name: get_weather
            arguments: { city: "Tokyo" }
            argument_chunk_chars: 12
        cadence:
          ttft: "40ms"
          tokens_per_sec: 120
          jitter: "5ms"
          seed: 42`,
      },
      {
        id: 'ts',
        label: 'TypeScript',
        filename: 'tests/agent-stream.test.ts',
        language: 'typescript',
        cliCommand: 'npx vitest run tests/agent-stream.test.ts',
        code: `import { setupServer } from "ferrimock/node";
import { ai, AiResponse } from "ferrimock";

export const server = setupServer(
  ai.anthropic.messages(
    { model: "claude-*", prompt: "weather", hasToolResult: false },
    () => AiResponse.toolCall("get_weather", { city: "Tokyo" }),
  ),
  ai.anthropic.messages({ toolResult: "get_weather" }, () =>
    AiResponse.thinking(
      "Synthesizing weather tool output...",
      "It is 22°C and sunny in Tokyo.",
      { cadence: { ttftMs: 40, tokensPerSec: 120, seed: 42 } },
    ),
  ),
  ai.openai.chat({ prompt: "rate-limit" }, () =>
    AiResponse.error({ kind: "rate_limit", rate: 1.0, retryAfter: 5 }),
  ),
);`,
      },
      {
        id: 'rust',
        label: 'Rust',
        filename: 'src/mock_ai.rs',
        language: 'rust',
        cliCommand: 'cargo test --test agent_loop',
        code: `use ferrimock::handler::{ai, AiResponse};
use ferrimock::prelude::*;

pub fn register_ai_mocks(registry: &MockRegistry) {
    registry.add_mock(ai::anthropic_messages(|_ctx| async move {
        Ok(AiResponse::tool_call(
            "get_weather",
            serde_json::json!({ "city": "Tokyo" }),
        ))
    }));

    registry.add_mock(ai::openai_chat(|_ctx| async move {
        Ok(AiResponse::text("It is 22°C and sunny in Tokyo."))
    }));
}`,
      },
    ],
  },
];

export function ProtocolsShowcaseSection() {
  const [activeId, setActiveId] = useState<ProtocolId>('http');
  const [activeLang, setActiveLang] = useState<LangTabId>('yaml');
  const [copied, setCopied] = useState(false);

  const activeProtocol =
    PROTOCOL_ITEMS.find((item) => item.id === activeId) ?? PROTOCOL_ITEMS[0];

  const activeCodeTab =
    activeProtocol.codeTabs.find((tab) => tab.id === activeLang) ??
    activeProtocol.codeTabs[0];

  const handleCopy = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard.writeText(activeCodeTab.code);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    }
  };

  return (
    <section className="fm-section" id="protocols">
      <div className="fm-container">
        {/* Section Header */}
        <div className="fm-section-header">
          <span className="fm-eyebrow">
            FOUR FIRST-CLASS PROTOCOLS · ONE 3-VERB GRAMMAR
          </span>
          <h2 className="fm-section-title">
            HTTP, GraphQL, MCP &amp; AI streams — zero bolted-on wrappers.
          </h2>
          <p className="fm-section-desc">
            Every protocol compiles into the same wait-free Rust{' '}
            <code>ArcSwap</code> routing engine using <code>match.*</code>,{' '}
            <code>response.*</code>, and <code>serve:</code> — backed by one
            shared relational <code>world:</code> across YAML, TypeScript, and
            Rust.
          </p>
        </div>

        {/* Segmented Horizontal Protocol Switcher */}
        <div
          className="fm-surface-selectors"
          role="tablist"
          aria-label="First-class ferrimock protocols"
        >
          {PROTOCOL_ITEMS.map((item) => {
            const isActive = item.id === activeProtocol.id;
            return (
              <button
                key={item.id}
                type="button"
                role="tab"
                aria-selected={isActive}
                className={`fm-surface-card${isActive ? ' is-active' : ''}`}
                onClick={() => {
                  setActiveId(item.id);
                  setCopied(false);
                }}
              >
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    width: '100%',
                    gap: '8px',
                    marginBottom: '8px',
                  }}
                >
                  <span
                    className="fm-surface-eyebrow"
                    style={{ marginBottom: 0 }}
                  >
                    {item.tabLabel}
                  </span>
                  <span
                    style={{
                      fontFamily: 'var(--rp-font-family-mono)',
                      fontSize: '0.64rem',
                      fontWeight: 600,
                      padding: '2px 6px',
                      borderRadius: '4px',
                      background: isActive
                        ? 'var(--fm-emerald-bg, rgba(16, 185, 129, 0.14))'
                        : 'var(--fm-surface-muted)',
                      color: isActive
                        ? 'var(--fm-emerald, #059669)'
                        : 'var(--fm-ink-subtle)',
                      border: isActive
                        ? '1px solid rgba(16, 185, 129, 0.32)'
                        : '1px solid var(--fm-border)',
                    }}
                  >
                    {item.index}
                  </span>
                </div>
                <span className="fm-surface-title">{item.title}</span>
                <span className="fm-surface-tagline">{item.tagline}</span>
              </button>
            );
          })}
        </div>

        {/* Two-Column Protocol Bento Explorer */}
        <div className="fm-surface-drawer" role="tabpanel">
          {/* Left Panel: Protocol Capabilities & Deep-Dive Links */}
          <div className="fm-surface-info">
            <div className="fm-surface-drawer-head">
              <div
                style={{
                  display: 'flex',
                  flexWrap: 'wrap',
                  alignItems: 'center',
                  gap: '8px',
                  marginBottom: '10px',
                }}
              >
                <span className="fm-eyebrow" style={{ marginBottom: 0 }}>
                  {activeProtocol.eyebrow}
                </span>
                <span
                  style={{
                    fontFamily: 'var(--rp-font-family-mono)',
                    fontSize: '0.67rem',
                    fontWeight: 700,
                    padding: '2px 8px',
                    borderRadius: '999px',
                    background:
                      'var(--fm-emerald-bg, rgba(16, 185, 129, 0.12))',
                    color: 'var(--fm-emerald, #059669)',
                    border: '1px solid rgba(16, 185, 129, 0.3)',
                  }}
                >
                  {activeProtocol.badge}
                </span>
              </div>
              <h3 className="fm-surface-drawer-title">
                {activeProtocol.title}
              </h3>
              <p className="fm-surface-drawer-desc">
                {activeProtocol.description}
              </p>
            </div>

            {/* 4 Capability Chips */}
            <div
              style={{
                display: 'flex',
                flexWrap: 'wrap',
                gap: '7px',
                marginBottom: '18px',
              }}
            >
              {activeProtocol.capabilityChips.map((chip) => (
                <span
                  key={chip}
                  style={{
                    fontFamily: 'var(--rp-font-family-mono)',
                    fontSize: '0.7rem',
                    fontWeight: 600,
                    padding: '4px 9px',
                    borderRadius: '6px',
                    background: 'var(--fm-surface-muted)',
                    color: 'var(--fm-ink)',
                    border: '1px solid var(--fm-border-strong)',
                  }}
                >
                  {chip}
                </span>
              ))}
            </div>

            {/* 4 Concrete Capability Bullets */}
            <ul className="fm-check-list">
              {activeProtocol.highlights.map((point) => (
                <li key={point}>
                  <span
                    className="fm-check-mark"
                    aria-hidden="true"
                    style={{ color: 'var(--fm-emerald, #059669)' }}
                  >
                    ✓
                  </span>
                  <span>{point}</span>
                </li>
              ))}
            </ul>

            {/* Quick CLI Command */}
            <div className="fm-surface-cli">
              <span className="fm-terminal-prompt" style={{ color: '#34d399' }}>
                $
              </span>
              <code>{activeCodeTab.cliCommand}</code>
            </div>

            {/* Deep-Dive Doc Links */}
            <div className="fm-surface-links">
              {activeProtocol.links.map((link) => (
                <Link
                  key={link.href}
                  href={link.href}
                  className="fm-inline-link"
                >
                  {link.label}
                  <span aria-hidden="true">→</span>
                </Link>
              ))}
            </div>
          </div>

          {/* Right Panel: 3-Language Tabbed Code Workbench (YAML | TypeScript | Rust) */}
          <div className="fm-surface-code">
            <div
              className="fm-code-chrome fm-code-chrome-tabs"
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: '10px',
              }}
            >
              <div
                className="fm-code-tabs"
                role="tablist"
                aria-label={`${activeProtocol.title} implementation language`}
              >
                {activeProtocol.codeTabs.map((tab) => {
                  const isTabActive = tab.id === activeCodeTab.id;
                  return (
                    <button
                      key={tab.id}
                      type="button"
                      role="tab"
                      aria-selected={isTabActive}
                      className={`fm-code-tab${isTabActive ? ' is-active' : ''}`}
                      onClick={() => {
                        setActiveLang(tab.id);
                        setCopied(false);
                      }}
                    >
                      {tab.label}
                    </button>
                  );
                })}
              </div>

              <button
                type="button"
                className={`fm-copy-btn fm-copy-btn-dark${copied ? ' is-copied' : ''}`}
                onClick={handleCopy}
                aria-label={`Copy ${activeProtocol.title} ${activeCodeTab.label} example`}
              >
                {copied ? 'Copied' : 'Copy'}
              </button>
            </div>

            <div className="fm-terminal-subbar">
              <span className="fm-terminal-file">{activeCodeTab.filename}</span>
              <span className="fm-terminal-lang">{activeCodeTab.language}</span>
            </div>

            <div className="fm-code-scroll">
              <CodeView
                code={activeCodeTab.code}
                language={activeCodeTab.language}
              />
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
