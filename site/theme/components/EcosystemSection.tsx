import { withBase } from '@rspress/core/runtime';
import { Link } from '@rspress/core/theme';
import { useState } from 'react';
import { ArchitectureDiagram } from './ArchitectureDiagram';

type RuntimeTargetId = 'standalone' | 'ferridriver' | 'ferricheck';

interface RuntimeTarget {
  id: RuntimeTargetId;
  tab: string;
  badge: string;
  headline: string;
  summary: string;
  chips: string[];
  href: string;
  cta: string;
  docsUrl?: string;
  docsLabel?: string;
}

const RUNTIME_TARGETS: RuntimeTarget[] = [
  {
    id: 'standalone',
    tab: 'Standalone',
    badge: 'CLI · JS/TS · Rust',
    headline: 'Drop-in server, MSW SDK & Playwright fixture',
    summary:
      'Run declarative YAML mocks from a single binary, swap MSW for wait-free Rust via setupServer, or bind directly into Playwright.',
    chips: [
      'ferrimock mock serve',
      'ferrimock check',
      'setupServer',
      '@ferrimock/playwright',
    ],
    href: '/guide/quickstart',
    cta: 'Quickstart guide',
  },
  {
    id: 'ferridriver',
    tab: 'ferridriver',
    badge: 'Browser E2E',
    headline: 'In-process browser mocking & HAR trace gates',
    summary:
      'Intercept browser traffic natively inside ferridriver without a proxy hop, then verify captured HAR sessions inside ferridriver-gate.',
    chips: [
      'page.route_mock',
      'ferridriver-script',
      'ferridriver-mcp',
      'ferridriver-gate',
    ],
    href: '/sdk/ecosystem',
    cta: 'Integration guide',
    docsUrl: 'https://salamaashoush.github.io/ferridriver/',
    docsLabel: 'ferridriver docs',
  },
  {
    id: 'ferricheck',
    tab: 'ferricheck',
    badge: 'Airgapped Evals',
    headline: 'Deterministic egress mocks & compliance runners',
    summary:
      'Seal agent eval sandboxes behind EgressMockLayer, validate uploaded mock-packs on ingest, and verify MCP/LLM streams inside check runners.',
    chips: [
      'EgressMockLayer',
      'mock-pack upload gate',
      'MCP conformance runner',
      'LLM SSE grammar checks',
    ],
    href: '/sdk/ecosystem',
    cta: 'Integration guide',
    docsUrl: 'https://ferricheck.com/docs',
    docsLabel: 'ferricheck docs',
  },
];

const MICRO_LATENCIES = [
  { label: 'Fast miss', ns: '27.6 ns', pct: 8 },
  { label: 'Tier-1 literal', ns: '101.9 ns', pct: 22 },
  { label: 'Tier-2 template', ns: '329.1 ns', pct: 55 },
  { label: 'Tier-3 Tera', ns: '669.9 ns', pct: 100 },
];

const BENTO_STYLES = `
.fm-bento-section {
  position: relative;
  padding: 72px 0 84px;
  border-top: 1px solid var(--fm-border, rgba(148, 163, 184, 0.16));
}

.fm-bento-head {
  display: grid;
  grid-template-columns: minmax(0, 1.15fr) minmax(0, 0.85fr);
  gap: 24px 40px;
  align-items: end;
  margin-bottom: 32px;
}

.fm-bento-eyebrow {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.72rem;
  font-weight: 700;
  letter-spacing: 0.11em;
  text-transform: uppercase;
  color: var(--fm-accent, #10b981);
  margin-bottom: 10px;
}

.fm-bento-eyebrow::before {
  content: "";
  width: 18px;
  height: 2px;
  border-radius: 99px;
  background: linear-gradient(90deg, var(--fm-accent, #10b981), var(--fm-cyan, #22d3ee));
}

.fm-bento-title {
  font-family: var(--fm-font-display, var(--rp-font-family-base));
  font-size: clamp(1.75rem, 2.9vw, 2.35rem);
  font-weight: 750;
  line-height: 1.1;
  letter-spacing: -0.03em;
  color: var(--fm-ink, inherit);
  margin: 0;
}

.fm-bento-lead {
  font-size: 0.96rem;
  line-height: 1.62;
  color: var(--fm-ink-muted, #64748b);
  margin: 0;
}

.fm-bento-lead code {
  font-family: var(--rp-font-family-mono);
  font-size: 0.86em;
  padding: 1px 6px;
  border-radius: 5px;
  background: rgba(16, 185, 129, 0.12);
  color: var(--fm-accent, #10b981);
}

.fm-bento-grid {
  display: grid;
  grid-template-columns: repeat(12, minmax(0, 1fr));
  gap: 16px;
}

.fm-bento-circuit {
  grid-column: span 8;
  grid-row: span 2;
  min-width: 0;
}

.fm-bento-tile {
  position: relative;
  display: flex;
  flex-direction: column;
  padding: 20px 22px;
  border-radius: 16px;
  background: linear-gradient(165deg, #0d1526 0%, #090f1d 100%);
  border: 1px solid rgba(148, 163, 184, 0.16);
  color: #e2e8f0;
  box-shadow: 0 16px 38px -24px rgba(2, 6, 23, 0.65), inset 0 1px 0 rgba(255, 255, 255, 0.04);
  overflow: hidden;
  min-width: 0;
}

.fm-bento-tile::before {
  content: "";
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  height: 2px;
  background: linear-gradient(90deg, transparent, rgba(16, 185, 129, 0.65), rgba(34, 211, 238, 0.55), transparent);
  opacity: 0.65;
}

.fm-bento-tile.is-violet::before {
  background: linear-gradient(90deg, transparent, rgba(34, 211, 238, 0.6), rgba(167, 139, 250, 0.72), transparent);
}

.fm-bento-right-top {
  grid-column: span 4;
}

.fm-bento-right-bot {
  grid-column: span 4;
}

.fm-bento-bot {
  grid-column: span 4;
}

.fm-bento-tag {
  font-family: var(--rp-font-family-mono);
  font-size: 0.67rem;
  font-weight: 700;
  letter-spacing: 0.1em;
  text-transform: uppercase;
  color: #34d399;
  margin-bottom: 8px;
}

.fm-bento-tile.is-violet .fm-bento-tag {
  color: #c4b5fd;
}

.fm-bento-tile.is-cyan .fm-bento-tag {
  color: #67e8f9;
}

.fm-bento-kpi-row {
  display: flex;
  align-items: baseline;
  gap: 10px;
  margin-bottom: 4px;
}

.fm-bento-kpi {
  font-family: var(--fm-font-display, var(--rp-font-family-base));
  font-size: 2.15rem;
  font-weight: 800;
  letter-spacing: -0.04em;
  font-variant-numeric: tabular-nums;
  background: linear-gradient(110deg, #34d399 0%, #22d3ee 100%);
  -webkit-background-clip: text;
  background-clip: text;
  color: transparent;
  line-height: 1.05;
}

.fm-bento-kpi-sub {
  font-family: var(--rp-font-family-mono);
  font-size: 0.74rem;
  color: #94a3b8;
}

.fm-bento-micro-bars {
  display: flex;
  flex-direction: column;
  gap: 7px;
  margin: 14px 0 14px;
}

.fm-bento-micro-row {
  display: grid;
  grid-template-columns: 92px minmax(0, 1fr) 58px;
  align-items: center;
  gap: 8px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.69rem;
}

.fm-bento-micro-lbl {
  color: #94a3b8;
  white-space: nowrap;
}

.fm-bento-micro-rail {
  height: 6px;
  border-radius: 999px;
  background: rgba(148, 163, 184, 0.14);
  overflow: hidden;
}

.fm-bento-micro-fill {
  height: 100%;
  border-radius: 999px;
  background: linear-gradient(90deg, #10b981, #22d3ee);
}

.fm-bento-micro-val {
  text-align: right;
  color: #e2e8f0;
  font-variant-numeric: tabular-nums;
}

.fm-bento-pills {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: auto;
}

.fm-bento-pill {
  font-family: var(--rp-font-family-mono);
  font-size: 0.68rem;
  font-weight: 600;
  padding: 4px 8px;
  border-radius: 6px;
  background: rgba(15, 23, 42, 0.85);
  border: 1px solid rgba(148, 163, 184, 0.18);
  color: #cbd5e1;
}

.fm-bento-pill.is-accent {
  background: rgba(16, 185, 129, 0.12);
  border-color: rgba(16, 185, 129, 0.36);
  color: #34d399;
}

.fm-bento-pill.is-violet {
  background: rgba(167, 139, 250, 0.12);
  border-color: rgba(167, 139, 250, 0.36);
  color: #c4b5fd;
}

.fm-bento-runtime-tabs {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 4px;
  padding: 3px;
  border-radius: 9px;
  background: rgba(2, 6, 23, 0.7);
  border: 1px solid rgba(148, 163, 184, 0.15);
  margin-bottom: 14px;
}

.fm-bento-rt-btn {
  border: none;
  background: transparent;
  color: #94a3b8;
  font-family: var(--rp-font-family-mono);
  font-size: 0.7rem;
  font-weight: 600;
  padding: 6px 4px;
  border-radius: 6px;
  cursor: pointer;
  transition: background-color 0.15s ease, color 0.15s ease;
}

.fm-bento-rt-btn:hover {
  color: #f8fafc;
}

.fm-bento-rt-btn.is-active {
  background: rgba(34, 211, 238, 0.16);
  color: #67e8f9;
}

.fm-bento-tile-title {
  font-family: var(--fm-font-display, var(--rp-font-family-base));
  font-size: 1.04rem;
  font-weight: 700;
  letter-spacing: -0.02em;
  color: #f8fafc;
  margin: 0 0 6px;
}

.fm-bento-tile-desc {
  font-size: 0.84rem;
  line-height: 1.54;
  color: #94a3b8;
  margin: 0 0 14px;
}

.fm-bento-tile-link {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  margin-top: 14px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.74rem;
  font-weight: 600;
  color: #34d399;
  text-decoration: none;
  transition: color 0.15s ease, gap 0.15s ease;
}

.fm-bento-tile-link:hover {
  color: #22d3ee;
  gap: 8px;
}

.fm-llms-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  margin-bottom: 12px;
}

.fm-llms-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 8px 10px;
  border-radius: 9px;
  background: rgba(2, 6, 23, 0.56);
  border: 1px solid rgba(148, 163, 184, 0.16);
}

.fm-llms-meta {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
}

.fm-llms-path {
  font-family: var(--rp-font-family-mono);
  font-size: 0.78rem;
  font-weight: 700;
  color: #f8fafc;
}

.fm-llms-size {
  font-family: var(--rp-font-family-mono);
  font-size: 0.67rem;
  color: #67e8f9;
  white-space: nowrap;
}

.fm-llms-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.fm-llms-btn {
  border: 1px solid rgba(148, 163, 184, 0.22);
  background: rgba(15, 23, 42, 0.85);
  color: #cbd5e1;
  font-family: var(--rp-font-family-mono);
  font-size: 0.68rem;
  font-weight: 600;
  padding: 4px 8px;
  border-radius: 6px;
  cursor: pointer;
  text-decoration: none;
  transition: border-color 0.15s ease, color 0.15s ease, background-color 0.15s ease;
}

.fm-llms-btn:hover {
  border-color: rgba(34, 211, 238, 0.5);
  color: #67e8f9;
}

.fm-llms-btn.is-copied {
  border-color: rgba(16, 185, 129, 0.6);
  background: rgba(16, 185, 129, 0.16);
  color: #34d399;
}

.fm-llms-note {
  font-size: 0.76rem;
  line-height: 1.48;
  color: #94a3b8;
  margin: auto 0 0;
}

.fm-llms-note strong {
  color: #e2e8f0;
}

@media (max-width: 1080px) {
  .fm-bento-head {
    grid-template-columns: 1fr;
    gap: 14px;
  }

  .fm-bento-circuit {
    grid-column: span 12;
    grid-row: span 1;
  }

  .fm-bento-right-top,
  .fm-bento-right-bot {
    grid-column: span 6;
  }

  .fm-bento-bot {
    grid-column: span 6;
  }

  .fm-bento-bot:last-child {
    grid-column: span 12;
  }
}

@media (max-width: 720px) {
  .fm-bento-section {
    padding: 54px 0 64px;
  }

  .fm-bento-right-top,
  .fm-bento-right-bot,
  .fm-bento-bot,
  .fm-bento-bot:last-child {
    grid-column: span 12;
  }
}
`;

export function EcosystemSection() {
  const [activeRuntimeId, setActiveRuntimeId] =
    useState<RuntimeTargetId>('standalone');
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const activeRuntime =
    RUNTIME_TARGETS.find((item) => item.id === activeRuntimeId) ??
    RUNTIME_TARGETS[0];

  const llmsTxtPath = withBase('/llms.txt');
  const llmsFullTxtPath = withBase('/llms-full.txt');

  const handleCopyDocUrl = (key: string, relativePath: string) => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      const origin =
        typeof window !== 'undefined' && window.location?.origin
          ? window.location.origin
          : 'https://salamaashoush.github.io';
      void navigator.clipboard.writeText(`${origin}${relativePath}`);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey(null), 1800);
    }
  };

  return (
    <section
      className="fm-bento-section"
      id="architecture"
      aria-label="Architecture and capabilities"
    >
      <style>{BENTO_STYLES}</style>
      <div className="fm-container">
        <div className="fm-bento-head">
          <div>
            <span className="fm-bento-eyebrow">
              ZERO-BLOAT DUAL-CRATE ARCHITECTURE
            </span>
            <h2 className="fm-bento-title">
              One lean runtime core. One pure-Rust verification peer.
            </h2>
          </div>
          <p className="fm-bento-lead">
            Compile YAML, OpenAPI, GraphQL, MCP manifests, and HAR recordings
            into one wait-free <code>ArcSwap</code> routing snapshot — serving
            traffic in <code>101.9 ns</code> while <code>ferrimock-verify</code>{' '}
            proves contracts with zero C++ or Z3 dependencies.
          </p>
        </div>

        <div className="fm-bento-grid">
          {/* Dominant Left Span (8 cols x 2 rows): Bespoke Animated Dual-Crate SVG Circuit */}
          <div className="fm-bento-circuit">
            <ArchitectureDiagram embedded />
          </div>

          {/* Right Top Tile (4 cols): Wait-Free Engine Telemetry */}
          <div className="fm-bento-tile fm-bento-right-top">
            <span className="fm-bento-tag">Wait-Free Engine Telemetry</span>
            <div className="fm-bento-kpi-row">
              <span className="fm-bento-kpi">101.9 ns</span>
              <span className="fm-bento-kpi-sub">9.8M req/s · Tier-1</span>
            </div>
            <div className="fm-bento-micro-bars">
              {MICRO_LATENCIES.map((row) => (
                <div key={row.label} className="fm-bento-micro-row">
                  <span className="fm-bento-micro-lbl">{row.label}</span>
                  <div className="fm-bento-micro-rail">
                    <div
                      className="fm-bento-micro-fill"
                      style={{ width: `${row.pct}%` }}
                    />
                  </div>
                  <span className="fm-bento-micro-val">{row.ns}</span>
                </div>
              ))}
            </div>
            <div className="fm-bento-pills">
              <span className="fm-bento-pill is-accent">8–12× vs MSW</span>
              <span className="fm-bento-pill">176 lean crates</span>
              <span className="fm-bento-pill">0 locks on read</span>
            </div>
          </div>

          {/* Right Bottom Tile (4 cols): Interactive Where It Runs Switcher */}
          <div
            className="fm-bento-tile is-cyan fm-bento-right-bot"
            id="ecosystem"
          >
            <span className="fm-bento-tag">
              Runs Everywhere · {activeRuntime.badge}
            </span>
            <div
              className="fm-bento-runtime-tabs"
              role="tablist"
              aria-label="Runtime integration targets"
            >
              {RUNTIME_TARGETS.map((target) => {
                const isActive = target.id === activeRuntime.id;
                return (
                  <button
                    key={target.id}
                    type="button"
                    role="tab"
                    aria-selected={isActive}
                    className={`fm-bento-rt-btn${isActive ? ' is-active' : ''}`}
                    onClick={() => setActiveRuntimeId(target.id)}
                  >
                    {target.tab}
                  </button>
                );
              })}
            </div>
            <h3 className="fm-bento-tile-title">{activeRuntime.headline}</h3>
            <p className="fm-bento-tile-desc">{activeRuntime.summary}</p>
            <div className="fm-bento-pills">
              {activeRuntime.chips.map((chip) => (
                <span key={chip} className="fm-bento-pill">
                  {chip}
                </span>
              ))}
            </div>
            <div
              style={{
                display: 'flex',
                flexWrap: 'wrap',
                gap: '16px',
                alignItems: 'center',
              }}
            >
              <Link href={activeRuntime.href} className="fm-bento-tile-link">
                {activeRuntime.cta} <span aria-hidden="true">→</span>
              </Link>
              {activeRuntime.docsUrl ? (
                <a
                  href={activeRuntime.docsUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="fm-bento-tile-link"
                >
                  {activeRuntime.docsLabel} <span aria-hidden="true">↗</span>
                </a>
              ) : null}
            </div>
          </div>

          {/* Bottom Row Tile 1 (4 cols): Stateful World & Timed Machines */}
          <div className="fm-bento-tile fm-bento-bot">
            <span className="fm-bento-tag">Stateful Execution</span>
            <h3 className="fm-bento-tile-title">Live World + Timed Machines</h3>
            <p className="fm-bento-tile-desc">
              Generate real CRUD entity stores directly from OpenAPI specs with
              ETags, If-Match CAS concurrency, timed state transitions, and
              deterministic SplitMix64 fault injection.
            </p>
            <div className="fm-bento-pills">
              <span className="fm-bento-pill is-accent">EntityStore CRUD</span>
              <span className="fm-bento-pill">ETag / 412 CAS</span>
              <span className="fm-bento-pill">SplitMix64 Chaos</span>
            </div>
          </div>

          {/* Bottom Row Tile 2 (4 cols): Pure-Rust Formal Proof */}
          <div className="fm-bento-tile is-violet fm-bento-bot">
            <span className="fm-bento-tag">ferrimock-verify · 0 Z3</span>
            <h3 className="fm-bento-tile-title">Mathematical Proof in CI</h3>
            <p className="fm-bento-tile-desc">
              Prove route shadowing with Minterm SFA, find minimal TEFSM
              counterexamples via BFS &amp; Tarjan SCC, verify WGL
              linearizability, and export runnable repro scripts.
            </p>
            <div className="fm-bento-pills">
              <span className="fm-bento-pill is-violet">V002 SFA</span>
              <span className="fm-bento-pill is-violet">V034 TEFSM</span>
              <span className="fm-bento-pill is-violet">V062 Taint</span>
              <span className="fm-bento-pill is-violet">MCP-01..09</span>
            </div>
          </div>

          {/* Bottom Row Tile 3 (4 cols): Agent-Ready Docs Bar */}
          <div className="fm-bento-tile is-cyan fm-bento-bot">
            <span className="fm-bento-tag">Agent-Ready Docs</span>
            <h3 className="fm-bento-tile-title">Machine-Readable Corpus</h3>
            <div className="fm-llms-list">
              <div className="fm-llms-row">
                <div className="fm-llms-meta">
                  <span className="fm-llms-path">/llms.txt</span>
                  <span className="fm-llms-size">8 KB index</span>
                </div>
                <div className="fm-llms-actions">
                  <button
                    type="button"
                    className={`fm-llms-btn${copiedKey === 'llms' ? ' is-copied' : ''}`}
                    onClick={() => handleCopyDocUrl('llms', llmsTxtPath)}
                  >
                    {copiedKey === 'llms' ? 'Copied' : 'Copy'}
                  </button>
                  <a
                    href={llmsTxtPath}
                    target="_blank"
                    rel="noreferrer"
                    className="fm-llms-btn"
                  >
                    ↗
                  </a>
                </div>
              </div>

              <div className="fm-llms-row">
                <div className="fm-llms-meta">
                  <span className="fm-llms-path">/llms-full.txt</span>
                  <span className="fm-llms-size">185 KB corpus</span>
                </div>
                <div className="fm-llms-actions">
                  <button
                    type="button"
                    className={`fm-llms-btn${copiedKey === 'llms-full' ? ' is-copied' : ''}`}
                    onClick={() =>
                      handleCopyDocUrl('llms-full', llmsFullTxtPath)
                    }
                  >
                    {copiedKey === 'llms-full' ? 'Copied' : 'Copy'}
                  </button>
                  <a
                    href={llmsFullTxtPath}
                    target="_blank"
                    rel="noreferrer"
                    className="fm-llms-btn"
                  >
                    ↗
                  </a>
                </div>
              </div>
            </div>
            <p className="fm-llms-note">
              Every doc page includes one-click <strong>Copy Markdown</strong>{' '}
              and direct <strong>Claude / ChatGPT</strong> handoff.
            </p>
          </div>
        </div>
      </div>
    </section>
  );
}

export { EcosystemSection as CapabilityBentoSection };
