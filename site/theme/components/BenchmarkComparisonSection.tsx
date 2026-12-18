import { Link } from '@rspress/core/theme';
import { useState } from 'react';
import {
  HAR_BENCH_ROWS,
  MSW_BENCH_ROWS,
  RUST_BENCH_ROWS,
  WHY_TEAMS_SWITCH,
} from '../data/landingData';

type BenchView = 'rust' | 'msw' | 'har';

export function BenchmarkComparisonSection() {
  const [view, setView] = useState<BenchView>('msw');
  const maxRustNs = Math.max(...RUST_BENCH_ROWS.map((r) => r.ns));

  return (
    <section className="fm-section" id="benchmarks">
      <div className="fm-container">
        <div className="fm-section-header">
          <span className="fm-eyebrow">Relentless Performance</span>
          <h2 className="fm-section-title">
            102 ns wait-free Rust matching. 8–12× faster than MSW.
          </h2>
          <p className="fm-section-desc">
            Every mock compiles into a wait-free <code>ArcSwap</code> routing
            snapshot with 3-tier template dispatch — delivering{' '}
            <code>9.8M req/s</code> in native Rust, <code>8–12×</code> faster
            declarative mocking in Bun, and linear <code>O(N)</code> HAR
            consolidation at <code>465k entries/s</code>.
          </p>
        </div>

        <div className="fm-bench-split">
          {/* Left: Interactive Verified Benchmark Chart */}
          <div className="fm-bench-panel">
            <div className="fm-bench-head">
              <div
                className="fm-segmented"
                role="tablist"
                aria-label="Benchmark category"
              >
                <button
                  type="button"
                  role="tab"
                  aria-selected={view === 'msw'}
                  className={`fm-seg-btn${view === 'msw' ? ' is-active' : ''}`}
                  onClick={() => setView('msw')}
                >
                  Bun vs MSW
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={view === 'rust'}
                  className={`fm-seg-btn${view === 'rust' ? ' is-active' : ''}`}
                  onClick={() => setView('rust')}
                >
                  Rust Criterion (ns)
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={view === 'har'}
                  className={`fm-seg-btn${view === 'har' ? ' is-active' : ''}`}
                  onClick={() => setView('har')}
                >
                  HAR &amp; Footprint
                </button>
              </div>

              {view === 'msw' && (
                <div className="fm-bench-legend" aria-hidden="true">
                  <span className="fm-legend-item">
                    <span className="fm-legend-swatch is-ferri" />
                    ferrimock
                  </span>
                  <span className="fm-legend-item">
                    <span className="fm-legend-swatch is-other" />
                    MSW
                  </span>
                </div>
              )}
            </div>

            {view === 'msw' && (
              <div className="fm-bench-rows">
                {MSW_BENCH_ROWS.map((row) => {
                  const maxVal = Math.max(row.ferriValue, row.mswValue);
                  const ferriPct = Math.max(
                    6,
                    Math.round((row.ferriValue / maxVal) * 100),
                  );
                  const mswPct = Math.max(
                    6,
                    Math.round((row.mswValue / maxVal) * 100),
                  );

                  return (
                    <div key={row.label} className="fm-bench-row">
                      <div className="fm-bench-row-top">
                        <div>
                          <div className="fm-bench-label">{row.label}</div>
                          <div className="fm-bench-note">{row.note}</div>
                        </div>
                        <span className="fm-bench-ratio">{row.ratioBadge}</span>
                      </div>

                      <div className="fm-bench-bars">
                        <div className="fm-bar-track">
                          <span className="fm-bar-name">ferrimock</span>
                          <div className="fm-bar-rail">
                            <div
                              className="fm-bar-fill is-ferri"
                              style={{ width: `${ferriPct}%` }}
                            />
                          </div>
                          <span className="fm-bar-val is-ferri">
                            {row.ferriDisplay}
                          </span>
                        </div>

                        <div className="fm-bar-track">
                          <span className="fm-bar-name">MSW</span>
                          <div className="fm-bar-rail">
                            <div
                              className="fm-bar-fill is-other"
                              style={{ width: `${mswPct}%` }}
                            />
                          </div>
                          <span className="fm-bar-val">{row.mswDisplay}</span>
                        </div>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}

            {view === 'rust' && (
              <div className="fm-rust-bench-list">
                {RUST_BENCH_ROWS.map((row) => {
                  const pct = Math.max(
                    4,
                    Math.round((row.ns / maxRustNs) * 100),
                  );
                  return (
                    <div key={row.label} className="fm-rust-bench-row">
                      <div className="fm-rust-bench-meta">
                        <span className="fm-rust-tier">{row.tier}</span>
                        <span className="fm-rust-name">{row.label}</span>
                        <span className="fm-rust-tput">{row.throughput}</span>
                      </div>
                      <div className="fm-rust-bar-wrap">
                        <div className="fm-bar-rail">
                          <div
                            className="fm-bar-fill is-ferri"
                            style={{ width: `${pct}%` }}
                          />
                        </div>
                        <span className="fm-bar-val is-ferri">
                          {row.display}
                        </span>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}

            {view === 'har' && (
              <div className="fm-bench-rows">
                {HAR_BENCH_ROWS.map((row) => (
                  <div key={row.label} className="fm-bench-row">
                    <div className="fm-bench-row-top">
                      <div>
                        <div className="fm-bench-label">{row.label}</div>
                        <div className="fm-bench-note">{row.detail}</div>
                      </div>
                      <span className="fm-bench-ratio">{row.badge}</span>
                    </div>
                    <div className="fm-rust-bar-wrap">
                      <div className="fm-bar-rail">
                        <div
                          className="fm-bar-fill is-ferri"
                          style={{ width: `${row.pct}%` }}
                        />
                      </div>
                      <span className="fm-bar-val is-ferri">{row.metric}</span>
                    </div>
                  </div>
                ))}
              </div>
            )}

            <p className="fm-bench-footnote">
              Measured on <code>ferrimock 0.11.0</code> release builds (
              <code>lto = &quot;fat&quot;</code>, <code>codegen-units = 1</code>
              ): Criterion <code>try_match_sync</code> microbenchmarks, Bun
              head-to-head vs MSW, and linear <code>O(N)</code> HAR
              consolidation (5,000 entries in 10.76 ms).
            </p>
          </div>

          {/* Right: High-Conviction "Why Teams Switch" Card */}
          <aside className="fm-tradeoffs-card">
            <div className="fm-tradeoffs-head">
              <span className="fm-eyebrow">Why Teams Switch</span>
              <h3 className="fm-tradeoffs-title">
                From MSW, WireMock, Prism &amp; Schemathesis — to one forged
                engine.
              </h3>
            </div>

            <div className="fm-tradeoffs-group">
              <ul className="fm-tradeoffs-list">
                {WHY_TEAMS_SWITCH.map((item) => (
                  <li key={item.title}>
                    <span className="fm-mark-win" aria-hidden="true">
                      ✓
                    </span>
                    <span>
                      <strong>{item.title}</strong> — {item.detail}
                    </span>
                  </li>
                ))}
              </ul>
            </div>

            <div className="fm-tradeoffs-footer">
              <Link href="/comparison/benchmarks" className="fm-inline-link">
                Read full benchmarks &amp; tool comparison
                <span aria-hidden="true">→</span>
              </Link>
              <Link href="/guide/from-msw" className="fm-inline-link">
                Migrate from MSW &amp; WireMock
                <span aria-hidden="true">→</span>
              </Link>
            </div>
          </aside>
        </div>
      </div>
    </section>
  );
}
