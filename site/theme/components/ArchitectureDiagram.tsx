import { Link } from '@rspress/core/theme';
import { useState } from 'react';

type SignalFocus = 'all' | 'runtime' | 'verify';

interface ArchitectureDiagramProps {
  embedded?: boolean;
}

const INPUT_NODES = [
  { id: 'yaml', title: 'YAML / JSON mocks', sub: 'match · response · serve' },
  { id: 'openapi', title: 'OpenAPI 3.0 / 3.1', sub: 'a whole backend' },
  { id: 'graphql', title: 'GraphQL SDL', sub: 'queries · subscriptions' },
  { id: 'types', title: 'Your own types', sub: 'Zod · ArkType · Valibot' },
  { id: 'mcp', title: 'MCP manifests', sub: '2026-07-28 and earlier' },
  { id: 'har', title: 'Recordings', sub: '.har · .har.zip · proxy' },
].map((node, i) => ({ ...node, y: 34 + i * 96 }));

/** `engine` and `verify` say which of the two crates a surface has. */
const SURFACE_NODES = [
  {
    id: 'cli',
    title: 'Command line',
    sub: 'serve · check · proxy',
    engine: true,
    verify: true,
  },
  {
    id: 'node',
    title: 'Node and Bun',
    sub: 'setupServer',
    engine: true,
    verify: true,
  },
  {
    id: 'browser',
    title: 'Browser',
    sub: 'setupWorker · Wasm',
    engine: true,
    verify: false,
  },
  {
    id: 'pw',
    title: 'Playwright',
    sub: '@ferrimock/playwright',
    engine: true,
    verify: false,
  },
  {
    id: 'rust',
    title: 'Rust',
    sub: 'cargo test · embedding',
    engine: true,
    verify: true,
  },
  {
    id: 'ci',
    title: 'Pull requests',
    sub: 'GitHub Action · SARIF',
    engine: false,
    verify: true,
  },
  {
    id: 'agents',
    title: 'Coding agents',
    sub: 'two skills',
    engine: false,
    verify: true,
  },
].map((node, i) => ({ ...node, y: 34 + i * 80 }));

const ENGINE_LINES = [
  'HTTP, SSE, WebSocket, GraphQL, MCP, LLM streams',
  'Linked records that remember what was created',
  'State machines with guards and timers',
  'Faults, delays and fake data from a seed',
];

const VERIFY_LINES = [
  'Which mocks can answer, and which never can',
  'Whether a workflow can break its own rules',
  'Whether a real server follows it',
  'Recordings, live servers, MCP and LLM endpoints',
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
  display: flex;
  align-items: center;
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
            What goes in, and where it runs
          </span>
        </div>

        <div
          className="fm-circuit-controls"
          role="toolbar"
          aria-label="Highlight signal path"
        >
          {(
            [
              { id: 'all', label: 'Both' },
              { id: 'runtime', label: 'Engine' },
              { id: 'verify', label: 'Verifier' },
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
          viewBox="0 0 920 588"
          className="fm-circuit-svg"
          role="img"
          aria-label="Mocks, API descriptions, your own types and recordings go into two Rust crates, the ferrimock engine and the ferrimock-verify verifier, which run on the command line, in Node and Bun, in the browser, in Playwright, in Rust, in pull requests and beside coding agents."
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
            cy="164"
            rx="200"
            ry="130"
            fill="url(#fm4-glow-em)"
            opacity={runtimeActive ? 1 : 0.2}
          />
          <ellipse
            cx="446"
            cy="452"
            rx="200"
            ry="130"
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
            WHAT YOU HAVE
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
            TWO RUST CRATES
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
            WHERE YOU USE IT
          </text>

          {/* Left Connectors: Inputs -> Runtime Crate & Verify Crate */}
          {INPUT_NODES.map((node, idx) => {
            const startY = node.y + 31;
            const rtTargetY = 90 + idx * 28;
            const vfTargetY = 366 + idx * 28;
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
              y1="288"
              x2="446"
              y2="328"
              stroke="#22d3ee"
              strokeWidth="1.6"
              strokeDasharray="3 3"
              opacity="0.7"
            />
            <rect
              x="384"
              y="298"
              width="124"
              height="20"
              rx="9.5"
              fill="#0b1324"
              stroke="rgba(34, 211, 238, 0.45)"
              strokeWidth="1"
            />
            <text
              x="446"
              y="311.5"
              textAnchor="middle"
              fill="#67e8f9"
              fontSize="8.8"
              fontWeight="600"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              the same files
            </text>
          </g>

          {/* Right Connectors: Dual Crates -> 6 Surfaces */}
          {SURFACE_NODES.map((surf, idx) => {
            const endY = surf.y + 28;
            const fromRuntime = surf.engine;
            const fromVerify = surf.verify;
            const rtStartY = 84 + idx * 26;
            const vfStartY = 360 + idx * 24;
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
                    {verifyActive && !surf.engine && (
                      <circle r="2.5" fill="#a78bfa" className="fm-sig-photon">
                        <animateMotion
                          dur={`${2.8 + (idx % 2) * 0.4}s`}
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
                height="62"
                rx="11"
                fill="#0f172a"
                stroke="rgba(148, 163, 184, 0.22)"
                strokeWidth="1"
              />
              <circle cx="188" cy={node.y + 31} r="3" fill="#10b981" />
              <text
                x="30"
                y={node.y + 27}
                fill="#f1f5f9"
                fontSize="13.4"
                fontWeight="700"
                fontFamily="system-ui, -apple-system, sans-serif"
              >
                {node.title}
              </text>
              <text
                x="30"
                y={node.y + 46}
                fill="#94a3b8"
                fontSize="10.4"
                fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
              >
                {node.sub}
              </text>
            </g>
          ))}

          <g className={`fm-sig-crate${runtimeActive ? '' : ' is-dim'}`}>
            <rect
              x="268"
              y="34"
              width="356"
              height="254"
              rx="16"
              fill="url(#fm4-grad-em)"
              stroke="#10b981"
              strokeWidth="1.4"
              strokeOpacity="0.72"
            />
            <rect
              x="288"
              y="54"
              width="148"
              height="24"
              rx="12"
              fill="rgba(16, 185, 129, 0.16)"
              stroke="#10b981"
              strokeOpacity="0.45"
              strokeWidth="0.9"
            />
            <text
              x="362"
              y="70"
              textAnchor="middle"
              fill="#34d399"
              fontSize="10.4"
              fontWeight="700"
              letterSpacing="0.6"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              ABOUT 100 CRATES
            </text>
            <text
              x="604"
              y="70"
              textAnchor="end"
              fill="#67e8f9"
              fontSize="11"
              fontWeight="600"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              101.9 ns a match
            </text>
            <text
              x="288"
              y="116"
              fill="#f8fafc"
              fontSize="23"
              fontWeight="700"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              ferrimock
            </text>
            <text
              x="288"
              y="140"
              fill="#94a3b8"
              fontSize="13"
              fontFamily="system-ui, -apple-system, sans-serif"
            >
              The engine that answers
            </text>
            {ENGINE_LINES.map((line, i) => (
              <g key={line}>
                <circle cx="292" cy={170 + i * 25} r="2.6" fill="#34d399" />
                <text
                  x="304"
                  y={174 + i * 25}
                  fill="#cbd5e1"
                  fontSize="12.4"
                  fontFamily="system-ui, -apple-system, sans-serif"
                >
                  {line}
                </text>
              </g>
            ))}
          </g>

          <g className={`fm-sig-crate${verifyActive ? '' : ' is-dim'}`}>
            <rect
              x="268"
              y="328"
              width="356"
              height="246"
              rx="16"
              fill="url(#fm4-grad-vi)"
              stroke="#a78bfa"
              strokeWidth="1.4"
              strokeOpacity="0.72"
            />
            <rect
              x="288"
              y="348"
              width="106"
              height="24"
              rx="12"
              fill="rgba(167, 139, 250, 0.16)"
              stroke="#a78bfa"
              strokeOpacity="0.45"
              strokeWidth="0.9"
            />
            <text
              x="341"
              y="364"
              textAnchor="middle"
              fill="#c4b5fd"
              fontSize="10.4"
              fontWeight="700"
              letterSpacing="0.6"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              PURE RUST
            </text>
            <text
              x="604"
              y="364"
              textAnchor="end"
              fill="#67e8f9"
              fontSize="11"
              fontWeight="600"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              no solver to install
            </text>
            <text
              x="288"
              y="410"
              fill="#f8fafc"
              fontSize="23"
              fontWeight="700"
              fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
            >
              ferrimock-verify
            </text>
            <text
              x="288"
              y="434"
              fill="#94a3b8"
              fontSize="13"
              fontFamily="system-ui, -apple-system, sans-serif"
            >
              The verifier that checks
            </text>
            {VERIFY_LINES.map((line, i) => (
              <g key={line}>
                <circle cx="292" cy={464 + i * 25} r="2.6" fill="#c4b5fd" />
                <text
                  x="304"
                  y={468 + i * 25}
                  fill="#cbd5e1"
                  fontSize="12.4"
                  fontFamily="system-ui, -apple-system, sans-serif"
                >
                  {line}
                </text>
              </g>
            ))}
          </g>

          {/* Column 3 Nodes: 6 Surfaces */}
          {SURFACE_NODES.map((surf) => {
            const accent = surf.engine ? '#22d3ee' : '#a78bfa';
            return (
              <g key={surf.id} className="fm-sig-node">
                <rect
                  x="704"
                  y={surf.y}
                  width="198"
                  height="56"
                  rx="11"
                  fill="#0f172a"
                  stroke={
                    surf.id === 'browser'
                      ? 'rgba(16, 185, 129, 0.5)'
                      : 'rgba(148, 163, 184, 0.22)'
                  }
                  strokeWidth="1"
                />
                <circle cx="704" cy={surf.y + 28} r="2.8" fill={accent} />
                <text
                  x="716"
                  y={surf.y + 25}
                  fill="#f8fafc"
                  fontSize="13"
                  fontWeight="700"
                  fontFamily="system-ui, -apple-system, sans-serif"
                >
                  {surf.title}
                </text>
                <text
                  x="716"
                  y={surf.y + 42}
                  fill="#94a3b8"
                  fontSize="10.4"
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
            How matching works <span aria-hidden="true">→</span>
          </Link>
          <Link href="/verify/overview" className="fm-circuit-link">
            What it proves <span aria-hidden="true">→</span>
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
            Engine
          </span>
          <span>
            <span
              className="fm-circuit-dot"
              style={{ background: 'var(--fm-cyan, #22d3ee)' }}
            />
            Your tools
          </span>
          <span>
            <span
              className="fm-circuit-dot"
              style={{ background: 'var(--fm-violet, #a78bfa)' }}
            />
            Verifier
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
          <span className="fm-eyebrow">HOW IT FITS TOGETHER</span>
          <h2 className="fm-section-title">
            One engine that answers. One verifier that checks.
          </h2>
        </div>
        {diagramContent}
      </div>
    </section>
  );
}
