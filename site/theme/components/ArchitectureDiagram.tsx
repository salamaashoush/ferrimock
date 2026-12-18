import { Link } from '@rspress/core/theme';

const TOP_INPUTS = [
  { label: 'YAML / JSON', sub: 'match.* · response.* · serve:' },
  { label: 'OpenAPI & GraphQL', sub: '3.x specs · SDL schemas' },
  { label: 'MCP & AI Specs', sub: '2025-11-25 · LLM streams' },
  { label: 'HAR & Traces', sub: 'VCR record · O(N) consolidate' },
];

const ENGINE_PILLS = [
  'Wait-Free ArcSwap 3-Tier Router',
  'Stateful Live World + ETags',
  'Timed Machines + Atomic times:',
  'Deterministic Chaos & QuickJS',
];

const VERIFY_PILLS = [
  'SFA Routing Lattice (V002)',
  'TEFSM BFS + Invariants (V034)',
  'Offline Trace RV (V062)',
  'MCP-01..09 & WGL (V080)',
];

const BOTTOM_TARGETS = [
  {
    name: 'Rust Crate',
    badge: '176 crates',
    detail: 'Zero-overhead cargo test & Axum/Tower embedder',
  },
  {
    name: 'ferrimock CLI',
    badge: 'Single Binary',
    detail: 'serve · proxy · mcp · check · world · diff',
  },
  {
    name: 'ferrimock (JS)',
    badge: 'NAPI',
    detail: 'MSW drop-in setupServer for Node & Bun',
  },
  {
    name: '@ferrimock/playwright',
    badge: 'Fixtures',
    detail: 'Wires Rust mock engine straight into page.route()',
  },
  {
    name: 'ferridriver & ferricheck',
    badge: 'Family',
    detail: 'Native in-process network mocking & verification',
  },
];

export function ArchitectureDiagram() {
  return (
    <section className="fm-section fm-section-alt" id="architecture">
      <div className="fm-container">
        <div className="fm-section-header">
          <span className="fm-eyebrow">Wait-Free Architecture</span>
          <h2 className="fm-section-title">
            One Rust core for runtime speed. One peer engine for formal proof.
          </h2>
          <p className="fm-section-desc">
            Every declarative file, OpenAPI spec, GraphQL schema, MCP manifest,
            or HAR recording compiles into an immutable <code>ArcSwap</code>{' '}
            routing snapshot — simultaneously consumable by the wait-free mock
            engine and the pure-Rust <code>ferrimock-verify</code> formal
            verifier.
          </p>
        </div>

        <div className="fm-arch-shell">
          {/* Tier 1: Spec & Recording Inputs */}
          <div className="fm-arch-tier fm-arch-tier-top">
            {TOP_INPUTS.map((node) => (
              <div key={node.label} className="fm-arch-node">
                <div className="fm-arch-node-title">{node.label}</div>
                <div className="fm-arch-node-sub">{node.sub}</div>
              </div>
            ))}
          </div>

          {/* Converging SVG Connectors */}
          <div className="fm-arch-connectors" aria-hidden="true">
            <svg
              viewBox="0 0 1000 56"
              preserveAspectRatio="none"
              className="fm-arch-svg"
              aria-hidden="true"
            >
              <title>
                Inputs converging into Ferrimock and Ferrimock-Verify
              </title>
              <path
                d="M 125 0 C 125 32, 340 20, 340 56"
                className="fm-arch-path"
              />
              <path
                d="M 375 0 C 375 28, 410 24, 410 56"
                className="fm-arch-path"
              />
              <path
                d="M 625 0 C 625 28, 590 24, 590 56"
                className="fm-arch-path"
              />
              <path
                d="M 875 0 C 875 32, 660 20, 660 56"
                className="fm-arch-path"
              />
              <path
                d="M 125 0 C 125 32, 340 20, 340 56"
                className="fm-arch-pulse"
              />
              <path
                d="M 375 0 C 375 28, 410 24, 410 56"
                className="fm-arch-pulse fm-arch-pulse-delay-1"
              />
              <path
                d="M 625 0 C 625 28, 590 24, 590 56"
                className="fm-arch-pulse fm-arch-pulse-delay-2"
              />
              <path
                d="M 875 0 C 875 32, 660 20, 660 56"
                className="fm-arch-pulse fm-arch-pulse-delay-3"
              />
            </svg>
          </div>

          {/* Tier 2: Dual Peer Cores — Runtime Engine + Pure-Rust Formal Verifier */}
          <div className="fm-arch-dual-core">
            <div className="fm-arch-core">
              <div className="fm-arch-core-head">
                <span className="fm-arch-core-tag">RUNTIME ENGINE</span>
                <h3 className="fm-arch-core-title">
                  <code>ferrimock</code> · Wait-Free <code>ArcSwap</code> 3-Tier
                  Core
                </h3>
                <p className="fm-arch-core-sub">
                  101.9 ns literal lookup, Radix param routing, 3-tier
                  templates, live CRUD World, timed state machines, and
                  deterministic chaos.
                </p>
              </div>
              <div className="fm-arch-pills">
                {ENGINE_PILLS.map((cap) => (
                  <span key={cap} className="fm-arch-pill">
                    {cap}
                  </span>
                ))}
              </div>
            </div>

            <div className="fm-arch-core fm-arch-core-verify">
              <div className="fm-arch-core-head">
                <span className="fm-arch-core-tag">PURE-RUST VERIFIER</span>
                <h3 className="fm-arch-core-title">
                  <code>ferrimock-verify</code> · Zero-Z3 Formal Engine
                </h3>
                <p className="fm-arch-core-sub">
                  Symbolic Finite Automata, TEFSM explicit-state BFS, HAR taint
                  monitoring, MCP-01..09 security &amp; WGL linearizability.
                </p>
              </div>
              <div className="fm-arch-pills">
                {VERIFY_PILLS.map((cap) => (
                  <span key={cap} className="fm-arch-pill">
                    {cap}
                  </span>
                ))}
              </div>
            </div>
          </div>

          {/* Diverging SVG Connectors */}
          <div className="fm-arch-connectors" aria-hidden="true">
            <svg
              viewBox="0 0 1000 56"
              preserveAspectRatio="none"
              className="fm-arch-svg"
              aria-hidden="true"
            >
              <title>
                Ferrimock cores dispatching across CLI, SDKs, and embedders
              </title>
              <path
                d="M 350 0 C 350 32, 100 20, 100 56"
                className="fm-arch-path"
              />
              <path
                d="M 420 0 C 420 28, 300 24, 300 56"
                className="fm-arch-path"
              />
              <path d="M 500 0 L 500 56" className="fm-arch-path" />
              <path
                d="M 580 0 C 580 28, 700 24, 700 56"
                className="fm-arch-path"
              />
              <path
                d="M 650 0 C 650 32, 900 20, 900 56"
                className="fm-arch-path"
              />
              <path
                d="M 350 0 C 350 32, 100 20, 100 56"
                className="fm-arch-pulse"
              />
              <path
                d="M 500 0 L 500 56"
                className="fm-arch-pulse fm-arch-pulse-delay-1"
              />
              <path
                d="M 650 0 C 650 32, 900 20, 900 56"
                className="fm-arch-pulse fm-arch-pulse-delay-2"
              />
            </svg>
          </div>

          {/* Tier 3: Five Runtime Surfaces & Embedders */}
          <div className="fm-arch-tier fm-arch-tier-bottom">
            {BOTTOM_TARGETS.map((target) => (
              <div
                key={target.name}
                className={`fm-arch-target${target.badge === 'Single Binary' ? ' is-default' : ''}`}
              >
                <div className="fm-arch-target-top">
                  <span className="fm-arch-target-name">{target.name}</span>
                  <span className="fm-arch-target-badge">{target.badge}</span>
                </div>
                <p className="fm-arch-target-detail">{target.detail}</p>
              </div>
            ))}
          </div>
        </div>

        <div className="fm-arch-footer">
          <Link href="/protocols/http" className="fm-inline-link">
            Wait-free 3-tier routing internals
            <span aria-hidden="true">→</span>
          </Link>
          <Link href="/sdk/rust" className="fm-inline-link">
            Embed in Rust (176 crates)
            <span aria-hidden="true">→</span>
          </Link>
          <Link href="/concepts/state-machines" className="fm-inline-link">
            Timed state machines &amp; chaos
            <span aria-hidden="true">→</span>
          </Link>
        </div>
      </div>
    </section>
  );
}
