import { Link } from '@rspress/core/theme';
import { useState } from 'react';

type SignalFocus = 'all' | 'runtime' | 'verify';

interface ArchitectureDiagramProps {
  embedded?: boolean;
}

const INPUT_NODES = [
  {
    id: 'yaml',
    y: 42,
    title: 'YAML / JSON Mocks',
    sub: 'match.* · response.*',
  },
  {
    id: 'openapi',
    y: 106,
    title: 'OpenAPI 3.0 / 3.1',
    sub: 'routes · schemas',
  },
  { id: 'graphql', y: 170, title: 'GraphQL SDL', sub: 'ops · variables' },
  { id: 'mcp', y: 234, title: 'MCP / server.json', sub: '2025-11-25 · AI SSE' },
  { id: 'har', y: 298, title: 'HAR / .har.zip', sub: 'VCR · O(N) traces' },
];

const SURFACE_NODES = [
  { id: 'rust', y: 34, title: 'Rust Crate', sub: 'cargo test · Tower' },
  { id: 'cli', y: 88, title: 'ferrimock CLI', sub: 'serve · check · diff' },
  { id: 'node', y: 142, title: 'Node & Bun', sub: '@ferrimock/core' },
  { id: 'pw', y: 196, title: 'Playwright', sub: '@ferrimock/playwright' },
  { id: 'fd', y: 250, title: 'ferridriver', sub: 'page.route_mock' },
  { id: 'fc', y: 304, title: 'ferricheck', sub: 'EgressMockLayer' },
];

const ARCHITECTURE_STYLES = `
.fm-circuit-wrap {
  display: flex;
  flex-direction: column;
  height: 100%;
  border-radius: 16px;
  background: linear-gradient(165deg, #0b1221 0%, #070c17 100%);
  border: 1px solid rgba(148, 163, 184, 0.16);
  box-shadow: 0 20px 50px -24px rgba(2, 6, 23, 0.72), inset 0 1px 0 rgba(255, 255, 255, 0.04);
  overflow: hidden;
  color: #e2e8f0;
}

.fm-circuit-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 14px 18px;
  background: rgba(15, 23, 42, 0.72);
  border-bottom: 1px solid rgba(148, 163, 184, 0.14);
}

.fm-circuit-bar-left {
  display: flex;
  align-items: center;
  gap: 10px;
}

.fm-circuit-led {
  width: 8px;
  height: 8px;
  border-radius: 999px;
  background: var(--fm-accent, #10b981);
  box-shadow: 0 0 10px rgba(16, 185, 129, 0.85);
}

.fm-circuit-title {
  font-family: var(--rp-font-family-mono);
  font-size: 0.74rem;
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: #cbd5e1;
}

.fm-circuit-controls {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px;
  border-radius: 8px;
  background: rgba(2, 6, 23, 0.65);
  border: 1px solid rgba(148, 163, 184, 0.15);
}

.fm-circuit-pill {
  border: none;
  background: transparent;
  color: #94a3b8;
  font-family: var(--rp-font-family-mono);
  font-size: 0.69rem;
  font-weight: 600;
  padding: 5px 9px;
  border-radius: 5px;
  cursor: pointer;
  transition: color 0.16s ease, background-color 0.16s ease;
}

.fm-circuit-pill:hover {
  color: #f1f5f9;
}

.fm-circuit-pill.is-active {
  background: rgba(16, 185, 129, 0.16);
  color: #34d399;
}

.fm-circuit-pill.is-active[data-mode="verify"] {
  background: rgba(167, 139, 250, 0.18);
  color: #c4b5fd;
}

.fm-circuit-stage {
  position: relative;
  flex: 1;
  padding: 18px 16px 14px;
  background-image: radial-gradient(rgba(148, 163, 184, 0.11) 1px, transparent 1px);
  background-size: 20px 20px;
  overflow-x: auto;
}

.fm-circuit-svg {
  display: block;
  width: 100%;
  min-width: 680px;
  height: auto;
}

.fm-sig-base {
  fill: none;
  stroke: rgba(148, 163, 184, 0.18);
  stroke-width: 1.35;
  transition: stroke 0.25s ease, opacity 0.25s ease;
}

.fm-sig-base.is-dim {
  opacity: 0.24;
}

.fm-sig-flow {
  fill: none;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-dasharray: 10 88;
  animation: fm4-signal-dash 3.6s linear infinite;
  transition: opacity 0.25s ease;
}

.fm-sig-flow.is-emerald {
  stroke: var(--fm-accent, #10b981);
}

.fm-sig-flow.is-cyan {
  stroke: var(--fm-cyan, #22d3ee);
  animation-duration: 3.1s;
}

.fm-sig-flow.is-violet {
  stroke: var(--fm-violet, #a78bfa);
  animation-duration: 3.9s;
}

.fm-sig-flow.is-dim {
  opacity: 0.12;
}

.fm-sig-node {
  transition: opacity 0.25s ease;
}

.fm-sig-node.is-dim {
  opacity: 0.38;
}

.fm-sig-crate {
  cursor: pointer;
  transition: opacity 0.25s ease, filter 0.25s ease;
}

.fm-sig-crate.is-dim {
  opacity: 0.42;
}

@keyframes fm4-signal-dash {
  from {
    stroke-dashoffset: 98;
  }
  to {
    stroke-dashoffset: 0;
  }
}

.fm-circuit-foot {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px 18px;
  padding: 12px 18px;
  background: rgba(15, 23, 42, 0.56);
  border-top: 1px solid rgba(148, 163, 184, 0.12);
}

.fm-circuit-links {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 16px;
}

.fm-circuit-link {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.72rem;
  font-weight: 600;
  color: #34d399;
  text-decoration: none;
  transition: color 0.15s ease, gap 0.15s ease;
}

.fm-circuit-link:hover {
  color: #22d3ee;
  gap: 8px;
}

.fm-circuit-legend {
  display: flex;
  align-items: center;
  gap: 14px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.68rem;
  color: #94a3b8;
}

.fm-circuit-dot {
  display: inline-block;
  width: 7px;
  height: 7px;
  border-radius: 999px;
  margin-right: 5px;
}

@media (prefers-reduced-motion: reduce) {
  .fm-sig-flow {
    animation: none;
    stroke-dasharray: none;
    opacity: 0.55;
  }
  .fm-sig-photon {
    display: none;
  }
}
`;

export function ArchitectureDiagram({
  embedded = true,
}: ArchitectureDiagramProps) {
  const [focus, setFocus] = useState<SignalFocus>('all');

  const runtimeActive = focus === 'all' || focus === 'runtime';
  const verifyActive = focus === 'all' || focus === 'verify';

  const diagramContent = (
    <div className="fm-circuit-wrap">
      <style>{ARCHITECTURE_STYLES}</style>

      <div className="fm-circuit-bar">
        <div className="fm-circuit-bar-left">
          <span className="fm-circuit-led" aria-hidden="true" />
          <span className="fm-circuit-title">
            Dual-Crate Signal Pipeline · Zero-Copy ArcSwap IR
          </span>
        </div>

        <div
          className="fm-circuit-controls"
          role="toolbar"
          aria-label="Highlight signal path"
        >
          {(
            [
              { id: 'all', label: 'All Signals' },
              { id: 'runtime', label: 'ferrimock' },
              { id: 'verify', label: 'ferrimock-verify' },
            ] as const
          ).map((opt) => (
            <button
              key={opt.id}
              type="button"
              data-mode={opt.id}
              aria-pressed={focus === opt.id}
              className={`fm-circuit-pill${focus === opt.id ? ' is-active' : ''}`}
              onClick={() => setFocus(opt.id)}
            >
              {opt.label}
            </button>
          ))}
        </div>
      </div>

      <div className="fm-circuit-stage">
        <svg
          viewBox="0 0 920 356"
          className="fm-circuit-svg"
          role="img"
          aria-label="Dual-crate architecture: five spec and recording inputs compile into ferrimock (176 lean crates) and ferrimock-verify (pure Rust, zero C++ or Z3) and fan out across six runtime surfaces."
        >
          <defs>
            <linearGradient
              id="fm4-grad-em"
              x1="0%"
              y1="0%"
              x2="100%"
              y2="100%"
            >
              <stop offset="0%" stopColor="#10b981" stopOpacity="0.22" />
              <stop offset="100%" stopColor="#22d3ee" stopOpacity="0.06" />
            </linearGradient>
            <linearGradient
              id="fm4-grad-vi"
              x1="0%"
              y1="0%"
              x2="100%"
              y2="100%"
            >
              <stop offset="0%" stopColor="#22d3ee" stopOpacity="0.16" />
              <stop offset="100%" stopColor="#a78bfa" stopOpacity="0.18" />
            </linearGradient>
            <radialGradient id="fm4-glow-em" cx="50%" cy="50%" r="50%">
              <stop offset="0%" stopColor="#10b981" stopOpacity="0.22" />
              <stop offset="100%" stopColor="#10b981" stopOpacity="0" />
            </radialGradient>
            <radialGradient id="fm4-glow-vi" cx="50%" cy="50%" r="50%">
              <stop offset="0%" stopColor="#a78bfa" stopOpacity="0.2" />
              <stop offset="100%" stopColor="#a78bfa" stopOpacity="0" />
            </radialGradient>
          </defs>

          {/* Subtle ambient radial glows behind the two peer crates */}
          <ellipse
            cx="446"
            cy="98"
            rx="190"
            ry="78"
            fill="url(#fm4-glow-em)"
            opacity={runtimeActive ? 1 : 0.2}
          />
          <ellipse
            cx="446"
            cy="264"
            rx="190"
            ry="78"
            fill="url(#fm4-glow-vi)"
            opacity={verifyActive ? 1 : 0.2}
          />

          {/* Column Labels */}
          <text
            x="18"
            y="16"
            fill="#64748b"
            fontSize="9.5"
            fontWeight="700"
            letterSpacing="1.3"
            fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
          >
            01 · INPUTS &amp; SPECS
          </text>
          <text
            x="270"
            y="16"
            fill="#64748b"
            fontSize="9.5"
            fontWeight="700"
            letterSpacing="1.3"
            fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
          >
            02 · TWO PEER RUST CRATES
          </text>
          <text
            x="706"
            y="16"
            fill="#64748b"
            fontSize="9.5"
            fontWeight="700"
            letterSpacing="1.3"
            fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
          >
            03 · 6 SURFACES
          </text>

          {/* Left Connectors: Inputs -> Runtime Crate & Verify Crate */}
          {INPUT_NODES.map((node, idx) => {
            const startY = node.y + 22;
            const rtTargetY = 62 + idx * 17;
            const vfTargetY = 228 + idx * 17;
            const rtPath = `M 188 ${startY} C 228 ${startY}, 230 ${rtTargetY}, 268 ${rtTargetY}`;
            const vfPath = `M 188 ${startY} C 234 ${startY}, 224 ${vfTargetY}, 268 ${vfTargetY}`;
            const rtId = `fm4-in-rt-${node.id}`;
            const vfId = `fm4-in-vf-${node.id}`;
            return (
              <g key={node.id}>
                <path
                  id={rtId}
                  d={rtPath}
                  className={`fm-sig-base${runtimeActive ? '' : ' is-dim'}`}
                />
                <path
                  d={rtPath}
                  className={`fm-sig-flow is-emerald${runtimeActive ? '' : ' is-dim'}`}
                  style={{ animationDelay: `${-idx * 0.55}s` }}
                />
                {runtimeActive && idx % 2 === 0 && (
                  <circle r="2.7" fill="#34d399" className="fm-sig-photon">
                    <animateMotion
                      dur={`${2.6 + idx * 0.35}s`}
                      repeatCount="indefinite"
                      begin={`${idx * 0.4}s`}
                    >
                      <mpath href={`#${rtId}`} />
                    </animateMotion>
                  </circle>
                )}

                <path
                  id={vfId}
                  d={vfPath}
                  className={`fm-sig-base${verifyActive ? '' : ' is-dim'}`}
                />
                <path
                  d={vfPath}
                  className={`fm-sig-flow is-violet${verifyActive ? '' : ' is-dim'}`}
                  style={{ animationDelay: `${-idx * 0.65 - 0.3}s` }}
                />
                {verifyActive && idx % 2 === 1 && (
                  <circle r="2.5" fill="#c4b5fd" className="fm-sig-photon">
                    <animateMotion
                      dur={`${3.1 + idx * 0.25}s`}
                      repeatCount="indefinite"
                      begin={`${idx * 0.5}s`}
                    >
                      <mpath href={`#${vfId}`} />
                    </animateMotion>
                  </circle>
                )}
              </g>
            );
          })}

          {/* Vertical Peer Bus between ferrimock & ferrimock-verify */}
          <g>
            <line
              x1="446"
              y1="162"
              x2="446"
              y2="198"
              stroke="#22d3ee"
              strokeWidth="1.6"
              strokeDasharray="3 3"
              opacity="0.7"
            />
            <rect
              x="384"
              y="170"
              width="124"
              height="19"
              rx="9.5"
              fill="#0b1324"
              stroke="rgba(34, 211, 238, 0.45)"
              strokeWidth="1"
            />
            <text
              x="446"
              y="182.5"
              textAnchor="middle"
              fill="#67e8f9"
              fontSize="8.8"
              fontWeight="600"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              Shared ArcSwap IR
            </text>
          </g>

          {/* Right Connectors: Dual Crates -> 6 Surfaces */}
          {SURFACE_NODES.map((surf, idx) => {
            const endY = surf.y + 20;
            const fromRuntime = idx < 4;
            const fromVerify = idx === 0 || idx === 1 || idx >= 4;
            const rtStartY = 64 + idx * 14;
            const vfStartY = 230 + idx * 14;
            const rtOut = `M 624 ${rtStartY} C 664 ${rtStartY}, 664 ${endY}, 704 ${endY}`;
            const vfOut = `M 624 ${vfStartY} C 664 ${vfStartY}, 664 ${endY}, 704 ${endY}`;
            const rtOutId = `fm4-out-rt-${surf.id}`;
            const vfOutId = `fm4-out-vf-${surf.id}`;
            return (
              <g key={surf.id}>
                {fromRuntime && (
                  <>
                    <path
                      id={rtOutId}
                      d={rtOut}
                      className={`fm-sig-base${runtimeActive ? '' : ' is-dim'}`}
                    />
                    <path
                      d={rtOut}
                      className={`fm-sig-flow is-cyan${runtimeActive ? '' : ' is-dim'}`}
                      style={{ animationDelay: `${-idx * 0.45}s` }}
                    />
                    {runtimeActive && idx % 2 === 0 && (
                      <circle r="2.6" fill="#22d3ee" className="fm-sig-photon">
                        <animateMotion
                          dur={`${2.5 + idx * 0.3}s`}
                          repeatCount="indefinite"
                          begin={`${idx * 0.35}s`}
                        >
                          <mpath href={`#${rtOutId}`} />
                        </animateMotion>
                      </circle>
                    )}
                  </>
                )}
                {fromVerify && (
                  <>
                    <path
                      id={vfOutId}
                      d={vfOut}
                      className={`fm-sig-base${verifyActive ? '' : ' is-dim'}`}
                    />
                    <path
                      d={vfOut}
                      className={`fm-sig-flow is-violet${verifyActive ? '' : ' is-dim'}`}
                      style={{ animationDelay: `${-idx * 0.5}s` }}
                    />
                    {verifyActive && idx >= 4 && (
                      <circle r="2.5" fill="#a78bfa" className="fm-sig-photon">
                        <animateMotion
                          dur={`${2.8 + (idx - 4) * 0.4}s`}
                          repeatCount="indefinite"
                          begin="0.4s"
                        >
                          <mpath href={`#${vfOutId}`} />
                        </animateMotion>
                      </circle>
                    )}
                  </>
                )}
              </g>
            );
          })}

          {/* Column 1 Nodes: 5 Inputs */}
          {INPUT_NODES.map((node) => (
            <g key={node.id} className="fm-sig-node">
              <rect
                x="18"
                y={node.y}
                width="170"
                height="44"
                rx="9"
                fill="#0f172a"
                stroke="rgba(148, 163, 184, 0.22)"
                strokeWidth="1"
              />
              <circle cx="188" cy={node.y + 22} r="3" fill="#10b981" />
              <text
                x="30"
                y={node.y + 19}
                fill="#f1f5f9"
                fontSize="11.2"
                fontWeight="700"
                fontFamily="system-ui, -apple-system, sans-serif"
              >
                {node.title}
              </text>
              <text
                x="30"
                y={node.y + 34}
                fill="#94a3b8"
                fontSize="9.3"
                fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
              >
                {node.sub}
              </text>
            </g>
          ))}

          {/* Column 2 Top Crate: ferrimock (176 lean crates) */}
          <g className={`fm-sig-crate${runtimeActive ? '' : ' is-dim'}`}>
            <rect
              x="268"
              y="32"
              width="356"
              height="130"
              rx="13"
              fill="url(#fm4-grad-em)"
              stroke="#10b981"
              strokeWidth="1.4"
              strokeOpacity="0.72"
            />
            <rect
              x="284"
              y="46"
              width="124"
              height="20"
              rx="10"
              fill="rgba(16, 185, 129, 0.16)"
              stroke="rgba(16, 185, 129, 0.45)"
              strokeWidth="0.9"
            />
            <text
              x="346"
              y="59.5"
              textAnchor="middle"
              fill="#34d399"
              fontSize="9"
              fontWeight="700"
              letterSpacing="0.7"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              176 LEAN CRATES
            </text>
            <text
              x="608"
              y="59.5"
              textAnchor="end"
              fill="#67e8f9"
              fontSize="9.5"
              fontWeight="600"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              101.9 ns · 9.8M/s
            </text>
            <text
              x="284"
              y="91"
              fill="#f8fafc"
              fontSize="16"
              fontWeight="700"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              ferrimock
            </text>
            <text
              x="388"
              y="91"
              fill="#94a3b8"
              fontSize="11.5"
              fontWeight="500"
              fontFamily="system-ui, -apple-system, sans-serif"
            >
              Runtime Core
            </text>
            <text
              x="284"
              y="115"
              fill="#cbd5e1"
              fontSize="10"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              ArcSwap Wait-Free 3-Tier Router · Live World (EntityStore)
            </text>
            <text
              x="284"
              y="134"
              fill="#94a3b8"
              fontSize="10"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              Timed Machines · SplitMix64 Chaos · MCP &amp; AI Drivers
            </text>
          </g>

          {/* Column 2 Bottom Crate: ferrimock-verify (Pure Rust, 0 C++/Z3) */}
          <g className={`fm-sig-crate${verifyActive ? '' : ' is-dim'}`}>
            <rect
              x="268"
              y="198"
              width="356"
              height="136"
              rx="13"
              fill="url(#fm4-grad-vi)"
              stroke="#a78bfa"
              strokeWidth="1.4"
              strokeOpacity="0.72"
            />
            <rect
              x="284"
              y="212"
              width="148"
              height="20"
              rx="10"
              fill="rgba(167, 139, 250, 0.16)"
              stroke="rgba(167, 139, 250, 0.48)"
              strokeWidth="0.9"
            />
            <text
              x="358"
              y="225.5"
              textAnchor="middle"
              fill="#c4b5fd"
              fontSize="9"
              fontWeight="700"
              letterSpacing="0.7"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              PURE RUST · 0 C++/Z3
            </text>
            <text
              x="608"
              y="225.5"
              textAnchor="end"
              fill="#67e8f9"
              fontSize="9.5"
              fontWeight="600"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              SARIF · --export-repro
            </text>
            <text
              x="284"
              y="257"
              fill="#f8fafc"
              fontSize="16"
              fontWeight="700"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              ferrimock-verify
            </text>
            <text
              x="456"
              y="257"
              fill="#94a3b8"
              fontSize="11.5"
              fontWeight="500"
              fontFamily="system-ui, -apple-system, sans-serif"
            >
              Formal Peer
            </text>
            <text
              x="284"
              y="281"
              fill="#cbd5e1"
              fontSize="10"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              Minterm SFA / Hopcroft DFA · TEFSM BFS &amp; Tarjan SCC
            </text>
            <text
              x="284"
              y="300"
              fill="#94a3b8"
              fontSize="10"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              WGL Linearizability · MCP/AI Oracles · Offline Trace RV
            </text>
          </g>

          {/* Column 3 Nodes: 6 Surfaces */}
          {SURFACE_NODES.map((surf, idx) => {
            const accent = idx >= 4 ? '#a78bfa' : '#22d3ee';
            return (
              <g key={surf.id} className="fm-sig-node">
                <rect
                  x="704"
                  y={surf.y}
                  width="198"
                  height="40"
                  rx="8.5"
                  fill="#0f172a"
                  stroke={
                    idx === 1
                      ? 'rgba(16, 185, 129, 0.5)'
                      : 'rgba(148, 163, 184, 0.22)'
                  }
                  strokeWidth="1"
                />
                <circle cx="704" cy={surf.y + 20} r="2.8" fill={accent} />
                <text
                  x="716"
                  y={surf.y + 17.5}
                  fill="#f8fafc"
                  fontSize="11"
                  fontWeight="700"
                  fontFamily="system-ui, -apple-system, sans-serif"
                >
                  {surf.title}
                </text>
                <text
                  x="716"
                  y={surf.y + 31.5}
                  fill="#94a3b8"
                  fontSize="9"
                  fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
                >
                  {surf.sub}
                </text>
              </g>
            );
          })}
        </svg>
      </div>

      <div className="fm-circuit-foot">
        <div className="fm-circuit-links">
          <Link href="/protocols/http" className="fm-circuit-link">
            3-tier routing <span aria-hidden="true">→</span>
          </Link>
          <Link href="/sdk/rust" className="fm-circuit-link">
            Rust embedder <span aria-hidden="true">→</span>
          </Link>
          <Link href="/verify/overview" className="fm-circuit-link">
            ferrimock-verify <span aria-hidden="true">→</span>
          </Link>
          <Link href="/concepts/state-machines" className="fm-circuit-link">
            State machines <span aria-hidden="true">→</span>
          </Link>
        </div>

        <div className="fm-circuit-legend" aria-hidden="true">
          <span>
            <span
              className="fm-circuit-dot"
              style={{ background: 'var(--fm-accent, #10b981)' }}
            />
            Runtime
          </span>
          <span>
            <span
              className="fm-circuit-dot"
              style={{ background: 'var(--fm-cyan, #22d3ee)' }}
            />
            SDKs
          </span>
          <span>
            <span
              className="fm-circuit-dot"
              style={{ background: 'var(--fm-violet, #a78bfa)' }}
            />
            Formal Proof
          </span>
        </div>
      </div>
    </div>
  );

  if (embedded) {
    return diagramContent;
  }

  return (
    <section className="fm-section" id="architecture">
      <div className="fm-container">
        <div className="fm-section-header">
          <span className="fm-eyebrow">ZERO-BLOAT DUAL-CRATE ARCHITECTURE</span>
          <h2 className="fm-section-title">
            One lean runtime core. One pure-Rust verification peer.
          </h2>
        </div>
        {diagramContent}
      </div>
    </section>
  );
}
