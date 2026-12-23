import { Link } from '@rspress/core/theme';
import { useState } from 'react';

type LabTab = 'msw' | 'rust' | 'har' | 'compare';

interface MswRow {
  label: string;
  note: string;
  badge: string;
  ferriLabel: string;
  mswLabel: string;
  ferriPct: number;
  mswPct: number;
}

interface CriterionRow {
  tier: string;
  label: string;
  ns: number;
  display: string;
  throughput: string;
}

interface HarScaleRow {
  entries: string;
  latency: string;
  throughput: string;
  pct: number;
}

type CellState = 'yes' | 'partial' | 'no';

interface MatrixCell {
  state: CellState;
  text: string;
}

interface MatrixRow {
  feature: string;
  ferrimock: MatrixCell;
  msw: MatrixCell;
  wiremock: MatrixCell;
  prism: MatrixCell;
  schemathesis: MatrixCell;
}

const MSW_ROWS: MswRow[] = [
  {
    label: 'Static JSON',
    note: 'The same answer every time',
    badge: '6.2× faster',
    ferriLabel: '3.0 µs',
    mswLabel: '18.4 µs',
    ferriPct: 16,
    mswPct: 100,
  },
  {
    label: 'Handler with a path parameter',
    note: 'A function that reads params',
    badge: '4.4× faster',
    ferriLabel: '3.9 µs',
    mswLabel: '17.0 µs',
    ferriPct: 23,
    mswPct: 100,
  },
  {
    label: 'Handler with fake data',
    note: 'fake.name() against Faker in MSW',
    badge: '6.5× faster',
    ferriLabel: '4.0 µs',
    mswLabel: '26.2 µs',
    ferriPct: 15,
    mswPct: 100,
  },
  {
    label: 'In the browser, 20 requests at once',
    note: 'setupWorker in Chromium, through the service worker',
    badge: '5.3× faster',
    ferriLabel: '3.8 ms',
    mswLabel: '20.3 ms',
    ferriPct: 19,
    mswPct: 100,
  },
];

const CRITERION_ROWS: CriterionRow[] = [
  {
    tier: 'miss',
    label: 'No mock matches',
    ns: 27.6,
    display: '27.6 ns',
    throughput: '36.3M/s',
  },
  {
    tier: 'exact',
    label: 'Fixed answer, exact path',
    ns: 101.9,
    display: '101.9 ns',
    throughput: '9.8M/s',
  },
  {
    tier: 'exact',
    label: 'JSON from the mock file',
    ns: 106.6,
    display: '106.6 ns',
    throughput: '9.4M/s',
  },
  {
    tier: 'host',
    label: 'Exact path on one host',
    ns: 114.1,
    display: '114.1 ns',
    throughput: '8.8M/s',
  },
  {
    tier: ':id',
    label: 'Path with :id',
    ns: 153.9,
    display: '153.9 ns',
    throughput: '6.5M/s',
  },
  {
    tier: 'more',
    label: 'Header and query as well',
    ns: 261.1,
    display: '261.1 ns',
    throughput: '3.8M/s',
  },
  {
    tier: '{{ }}',
    label: 'Template with values',
    ns: 329.1,
    display: '329.1 ns',
    throughput: '3.0M/s',
  },
  {
    tier: '{% %}',
    label: 'Template with logic',
    ns: 669.9,
    display: '669.9 ns',
    throughput: '1.5M/s',
  },
];

const HAR_ROWS: HarScaleRow[] = [
  { entries: '500 entries', latency: '1.59 ms', throughput: '315k/s', pct: 16 },
  {
    entries: '2,000 entries',
    latency: '4.08 ms',
    throughput: '490k/s',
    pct: 40,
  },
  {
    entries: '5,000 entries',
    latency: '10.76 ms',
    throughput: '465k/s',
    pct: 100,
  },
];

const MATRIX_ROWS: MatrixRow[] = [
  {
    feature: 'Tests in Node and Bun',
    ferrimock: { state: 'yes', text: 'setupServer' },
    msw: { state: 'yes', text: 'setupServer' },
    wiremock: { state: 'no', text: 'No' },
    prism: { state: 'no', text: 'No' },
    schemathesis: { state: 'no', text: 'No' },
  },
  {
    feature: 'In the browser',
    ferrimock: { state: 'yes', text: 'setupWorker' },
    msw: { state: 'yes', text: 'setupWorker' },
    wiremock: { state: 'no', text: 'No' },
    prism: { state: 'no', text: 'No' },
    schemathesis: { state: 'no', text: 'No' },
  },
  {
    feature: 'A server of its own',
    ferrimock: { state: 'yes', text: 'One binary' },
    msw: { state: 'no', text: 'No' },
    wiremock: { state: 'yes', text: 'JVM' },
    prism: { state: 'yes', text: 'Node' },
    schemathesis: { state: 'no', text: 'No' },
  },
  {
    feature: 'A backend from OpenAPI',
    ferrimock: { state: 'yes', text: 'Remembers writes' },
    msw: { state: 'partial', text: 'Write it yourself' },
    wiremock: { state: 'no', text: 'No' },
    prism: { state: 'partial', text: 'Forgets writes' },
    schemathesis: { state: 'no', text: 'No' },
  },
  {
    feature: 'Workflows with states',
    ferrimock: { state: 'yes', text: 'With timers' },
    msw: { state: 'no', text: 'Write it yourself' },
    wiremock: { state: 'partial', text: 'Scenarios' },
    prism: { state: 'no', text: 'No' },
    schemathesis: { state: 'partial', text: 'Follows links' },
  },
  {
    feature: 'MCP and LLM streams',
    ferrimock: { state: 'yes', text: 'Built in' },
    msw: { state: 'no', text: 'Write it yourself' },
    wiremock: { state: 'no', text: 'No' },
    prism: { state: 'no', text: 'No' },
    schemathesis: { state: 'no', text: 'No' },
  },
  {
    feature: 'Proofs about your mocks',
    ferrimock: { state: 'yes', text: 'ferrimock check' },
    msw: { state: 'no', text: 'No' },
    wiremock: { state: 'no', text: 'No' },
    prism: { state: 'no', text: 'No' },
    schemathesis: { state: 'no', text: 'No' },
  },
  {
    feature: 'Tests the real server',
    ferrimock: { state: 'yes', text: 'Against a workflow' },
    msw: { state: 'no', text: 'No' },
    wiremock: { state: 'no', text: 'No' },
    prism: { state: 'partial', text: 'As a proxy' },
    schemathesis: { state: 'yes', text: 'Against a schema' },
  },
];

const BENCH_LAB_STYLES = `
.fm-lab-section {
  padding: 88px 0;
  border-top: 1px solid var(--fm-border, rgba(148, 163, 184, 0.16));
}

.fm-lab-header {
  max-width: 780px;
  margin-bottom: 34px;
}

.fm-lab-eyebrow {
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

.fm-lab-eyebrow::before {
  content: "";
  width: 18px;
  height: 2px;
  border-radius: 99px;
  background: linear-gradient(90deg, var(--fm-accent, #10b981), var(--fm-cyan, #22d3ee));
}

.fm-lab-title {
  font-family: var(--fm-font-display, var(--rp-font-family-base));
  font-size: clamp(1.8rem, 3vw, 2.45rem);
  font-weight: 750;
  line-height: 1.1;
  letter-spacing: -0.03em;
  color: var(--fm-ink, inherit);
  margin: 0 0 12px;
}

.fm-lab-desc {
  font-size: 0.98rem;
  line-height: 1.62;
  color: var(--fm-ink-muted, #64748b);
  margin: 0;
}

.fm-lab-desc code {
  font-family: var(--rp-font-family-mono);
  font-size: 0.86em;
  padding: 1px 6px;
  border-radius: 5px;
  background: rgba(16, 185, 129, 0.12);
  color: var(--fm-accent, #10b981);
}

.fm-lab-shell {
  border-radius: 18px;
  background: linear-gradient(170deg, #0c1426 0%, #070c17 100%);
  border: 1px solid rgba(148, 163, 184, 0.18);
  box-shadow: 0 24px 60px -28px rgba(2, 6, 23, 0.78), inset 0 1px 0 rgba(255, 255, 255, 0.05);
  overflow: hidden;
  color: #e2e8f0;
}

.fm-lab-topbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 14px;
  padding: 16px 22px;
  background: rgba(15, 23, 42, 0.75);
  border-bottom: 1px solid rgba(148, 163, 184, 0.14);
}

.fm-lab-tabs {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 4px;
  padding: 4px;
  border-radius: 10px;
  background: rgba(2, 6, 23, 0.7);
  border: 1px solid rgba(148, 163, 184, 0.16);
}

.fm-lab-tab {
  border: none;
  background: transparent;
  color: #94a3b8;
  font-family: var(--rp-font-family-mono);
  font-size: 0.76rem;
  font-weight: 600;
  padding: 8px 14px;
  border-radius: 7px;
  cursor: pointer;
  transition: color 0.15s ease, background-color 0.15s ease, box-shadow 0.15s ease;
}

.fm-lab-tab:hover {
  color: #f8fafc;
}

.fm-lab-tab.is-active {
  background: linear-gradient(120deg, rgba(16, 185, 129, 0.2), rgba(34, 211, 238, 0.16));
  color: #34d399;
  box-shadow: inset 0 0 0 1px rgba(16, 185, 129, 0.42);
}

.fm-lab-legend {
  display: flex;
  align-items: center;
  gap: 16px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.73rem;
  color: #94a3b8;
}

.fm-lab-swatch {
  display: inline-block;
  width: 10px;
  height: 10px;
  border-radius: 3px;
  margin-right: 6px;
  vertical-align: -1px;
}

.fm-lab-swatch.is-ferri {
  background: linear-gradient(90deg, #10b981, #22d3ee);
  box-shadow: 0 0 10px rgba(16, 185, 129, 0.55);
}

.fm-lab-swatch.is-msw {
  background: #475569;
}

.fm-lab-body {
  padding: 26px 24px;
}

/* View 1: Bun vs MSW */
.fm-msw-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 18px;
}

.fm-msw-card {
  padding: 18px 20px;
  border-radius: 13px;
  background: rgba(15, 23, 42, 0.62);
  border: 1px solid rgba(148, 163, 184, 0.14);
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.fm-msw-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}

.fm-msw-name {
  font-size: 0.96rem;
  font-weight: 700;
  color: #f8fafc;
}

.fm-msw-note {
  font-size: 0.78rem;
  line-height: 1.45;
  color: #94a3b8;
  margin-top: 3px;
}

.fm-speed-badge {
  flex-shrink: 0;
  font-family: var(--rp-font-family-mono);
  font-size: 0.73rem;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  padding: 4px 10px;
  border-radius: 999px;
  background: rgba(16, 185, 129, 0.16);
  border: 1px solid rgba(16, 185, 129, 0.45);
  color: #34d399;
  box-shadow: 0 0 16px -6px rgba(16, 185, 129, 0.6);
}

.fm-dual-bars {
  display: flex;
  flex-direction: column;
  gap: 9px;
}

.fm-dual-track {
  display: grid;
  grid-template-columns: 74px minmax(0, 1fr) 98px;
  align-items: center;
  gap: 10px;
}

.fm-dual-lbl {
  font-family: var(--rp-font-family-mono);
  font-size: 0.72rem;
  color: #94a3b8;
}

.fm-dual-lbl.is-ferri {
  color: #e2e8f0;
  font-weight: 600;
}

.fm-dual-rail {
  height: 11px;
  border-radius: 999px;
  background: rgba(148, 163, 184, 0.12);
  overflow: hidden;
}

.fm-dual-fill {
  height: 100%;
  border-radius: 999px;
  transition: width 0.35s cubic-bezier(0.22, 1, 0.36, 1);
}

.fm-dual-fill.is-ferri {
  background: linear-gradient(90deg, #10b981 0%, #22d3ee 100%);
  box-shadow: 0 0 14px rgba(16, 185, 129, 0.45);
}

.fm-dual-fill.is-msw {
  background: linear-gradient(90deg, #334155 0%, #475569 100%);
}

.fm-dual-val {
  text-align: right;
  font-family: var(--rp-font-family-mono);
  font-size: 0.73rem;
  font-variant-numeric: tabular-nums;
  color: #94a3b8;
  white-space: nowrap;
}

.fm-dual-val.is-ferri {
  color: #67e8f9;
  font-weight: 700;
}

/* View 2: Rust Criterion */
.fm-crit-list {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.fm-crit-row {
  display: grid;
  grid-template-columns: 58px minmax(175px, 240px) minmax(0, 1fr) 82px 86px;
  align-items: center;
  gap: 12px;
  padding: 10px 14px;
  border-radius: 10px;
  background: rgba(15, 23, 42, 0.56);
  border: 1px solid rgba(148, 163, 184, 0.12);
}

.fm-crit-tier {
  text-align: center;
  font-family: var(--rp-font-family-mono);
  font-size: 0.66rem;
  font-weight: 700;
  padding: 3px 6px;
  border-radius: 5px;
  background: rgba(16, 185, 129, 0.14);
  border: 1px solid rgba(16, 185, 129, 0.35);
  color: #34d399;
}

.fm-crit-name {
  font-size: 0.85rem;
  font-weight: 600;
  color: #f1f5f9;
}

.fm-crit-ns {
  text-align: right;
  font-family: var(--rp-font-family-mono);
  font-size: 0.8rem;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  color: #f8fafc;
}

.fm-crit-tput {
  text-align: right;
  font-family: var(--rp-font-family-mono);
  font-size: 0.72rem;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  padding: 3px 8px;
  border-radius: 6px;
  background: rgba(34, 211, 238, 0.12);
  border: 1px solid rgba(34, 211, 238, 0.28);
  color: #67e8f9;
}

/* View 3: HAR O(N) & Footprint */
.fm-har-layout {
  display: grid;
  grid-template-columns: minmax(0, 1.15fr) minmax(0, 0.85fr);
  gap: 20px;
}

.fm-har-panel {
  padding: 20px;
  border-radius: 13px;
  background: rgba(15, 23, 42, 0.62);
  border: 1px solid rgba(148, 163, 184, 0.14);
}

.fm-har-panel-title {
  font-family: var(--rp-font-family-mono);
  font-size: 0.74rem;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: #34d399;
  margin: 0 0 16px;
}

.fm-har-rows {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.fm-har-row-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 7px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.8rem;
}

.fm-har-entries {
  font-weight: 700;
  color: #f8fafc;
}

.fm-har-metrics {
  display: flex;
  align-items: center;
  gap: 10px;
  font-variant-numeric: tabular-nums;
}

.fm-har-ms {
  color: #e2e8f0;
  font-weight: 700;
}

.fm-har-rate {
  font-size: 0.72rem;
  padding: 2px 7px;
  border-radius: 5px;
  background: rgba(16, 185, 129, 0.14);
  color: #34d399;
  border: 1px solid rgba(16, 185, 129, 0.34);
}

.fm-footprint-stack {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.fm-footprint-card {
  flex: 1;
  padding: 20px;
  border-radius: 13px;
  background: rgba(15, 23, 42, 0.62);
  border: 1px solid rgba(148, 163, 184, 0.16);
}

.fm-footprint-card.is-violet {
  border-color: rgba(167, 139, 250, 0.34);
  background: linear-gradient(145deg, rgba(167, 139, 250, 0.1), rgba(15, 23, 42, 0.72));
}

.fm-footprint-num {
  font-family: var(--fm-font-display, var(--rp-font-family-base));
  font-size: 2rem;
  font-weight: 800;
  letter-spacing: -0.04em;
  line-height: 1.05;
  color: #34d399;
  margin-bottom: 6px;
}

.fm-footprint-card.is-violet .fm-footprint-num {
  color: #c4b5fd;
}

.fm-footprint-title {
  font-size: 0.94rem;
  font-weight: 700;
  color: #f8fafc;
  margin: 0 0 6px;
}

.fm-footprint-desc {
  font-size: 0.8rem;
  line-height: 1.5;
  color: #94a3b8;
  margin: 0;
}

.fm-footprint-desc code {
  font-family: var(--rp-font-family-mono);
  font-size: 0.86em;
  color: #67e8f9;
}

/* View 4: Compare Tools Matrix */
.fm-lab-shell .fm-matrix-wrap {
  overflow-x: auto;
}

.fm-lab-shell .fm-matrix-table {
  width: 100%;
  min-width: 740px;
  border-collapse: separate;
  border-spacing: 0;
  background: transparent;
  font-size: 0.82rem;
}

.fm-lab-shell .fm-matrix-table th,
.fm-lab-shell .fm-matrix-table td {
  padding: 13px 14px;
  text-align: left;
  border-bottom: 1px solid rgba(148, 163, 184, 0.12);
}

.fm-lab-shell .fm-matrix-table th {
  font-family: var(--rp-font-family-mono);
  font-size: 0.74rem;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: #94a3b8;
  background: rgba(2, 6, 23, 0.45);
}

.fm-lab-shell .fm-matrix-table th.is-ferri,
.fm-lab-shell .fm-matrix-table td.is-ferri {
  background: rgba(16, 185, 129, 0.08);
  border-left: 1px solid rgba(16, 185, 129, 0.28);
  border-right: 1px solid rgba(16, 185, 129, 0.28);
}

.fm-lab-shell .fm-matrix-table th.is-ferri {
  color: #34d399;
  border-top: 2px solid #10b981;
}

.fm-lab-shell .fm-matrix-table tr:last-child td {
  border-bottom: none;
}

.fm-lab-shell .fm-matrix-table tr,
.fm-lab-shell .fm-matrix-table td {
  background-color: transparent;
}

.fm-lab-shell .fm-matrix-table td.is-ferri {
  background-color: rgba(16, 185, 129, 0.08);
}

.fm-lab-shell .fm-matrix-feat {
  font-weight: 600;
  color: #f1f5f9;
}

.fm-lab-shell .fm-cell-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.73rem;
  white-space: nowrap;
}

.fm-lab-shell .fm-cell-pill.is-yes {
  color: #34d399;
  font-weight: 700;
}

.fm-lab-shell .fm-cell-pill.is-partial {
  color: #cbd5e1;
}

.fm-lab-shell .fm-cell-pill.is-no {
  color: #64748b;
}

.fm-lab-footer {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 14px 24px;
  padding: 15px 22px;
  background: rgba(15, 23, 42, 0.58);
  border-top: 1px solid rgba(148, 163, 184, 0.14);
}

.fm-lab-footnote {
  font-family: var(--rp-font-family-mono);
  font-size: 0.72rem;
  color: #94a3b8;
  margin: 0;
}

.fm-lab-footnote code {
  color: #67e8f9;
}

.fm-lab-links {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 18px;
}

.fm-lab-link {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.76rem;
  font-weight: 600;
  color: #34d399;
  text-decoration: none;
  transition: color 0.15s ease, gap 0.15s ease;
}

.fm-lab-link:hover {
  color: #22d3ee;
  gap: 9px;
}

@media (max-width: 960px) {
  .fm-msw-grid,
  .fm-har-layout {
    grid-template-columns: 1fr;
  }

  .fm-crit-row {
    grid-template-columns: 52px minmax(0, 1fr) 74px 76px;
  }

  .fm-crit-row .fm-dual-rail {
    display: none;
  }
}

@media (max-width: 640px) {
  .fm-lab-section {
    padding: 64px 0;
  }

  .fm-lab-body {
    padding: 18px 16px;
  }

  .fm-dual-track {
    grid-template-columns: 66px minmax(0, 1fr) 86px;
    gap: 8px;
  }
}

@media (prefers-reduced-motion: reduce) {
  .fm-dual-fill {
    transition: none;
  }
}
`;

function renderMatrixCell(cell: MatrixCell) {
  const icon =
    cell.state === 'yes' ? '✓' : cell.state === 'partial' ? '◐' : '—';
  return (
    <span className={`fm-cell-pill is-${cell.state}`}>
      <span aria-hidden="true">{icon}</span>
      <span>{cell.text}</span>
    </span>
  );
}

export function BenchmarkComparisonSection() {
  const [tab, setTab] = useState<LabTab>('msw');
  const maxNs = Math.max(...CRITERION_ROWS.map((row) => row.ns));

  return (
    <section
      className="fm-lab-section"
      id="benchmarks"
      aria-label="Measured performance and tool comparison"
    >
      <style>{BENCH_LAB_STYLES}</style>
      <div className="fm-container">
        <div className="fm-lab-header">
          <span className="fm-lab-eyebrow">MEASURED</span>
          <h2 className="fm-lab-title">
            4 to 6 times faster than MSW 2, in the same tests.
          </h2>
          <p className="fm-lab-desc">
            Each library in a process of its own, on Bun and an Apple M5 Max. In
            Node it is 3 to 5 times, and about 20 times against MSW 3. One
            request at a time in the browser is 2 to 3 times faster.
          </p>
        </div>

        <div className="fm-lab-shell">
          <div className="fm-lab-topbar">
            <div
              className="fm-lab-tabs"
              role="tablist"
              aria-label="Benchmark and comparison views"
            >
              {(
                [
                  { id: 'msw', label: 'Against MSW 2' },
                  { id: 'rust', label: 'In Rust' },
                  { id: 'har', label: 'Recordings and size' },
                  { id: 'compare', label: 'Other tools' },
                ] as const
              ).map((item) => (
                <button
                  key={item.id}
                  type="button"
                  role="tab"
                  aria-selected={tab === item.id}
                  className={`fm-lab-tab${tab === item.id ? ' is-active' : ''}`}
                  onClick={() => setTab(item.id)}
                >
                  {item.label}
                </button>
              ))}
            </div>

            {tab === 'msw' && (
              <div className="fm-lab-legend" aria-hidden="true">
                <span>
                  <span className="fm-lab-swatch is-ferri" />
                  ferrimock
                </span>
                <span>
                  <span className="fm-lab-swatch is-msw" />
                  MSW 2
                </span>
              </div>
            )}
          </div>

          <div className="fm-lab-body" role="tabpanel">
            {tab === 'msw' && (
              <div className="fm-msw-grid">
                {MSW_ROWS.map((row) => (
                  <div key={row.label} className="fm-msw-card">
                    <div className="fm-msw-top">
                      <div>
                        <div className="fm-msw-name">{row.label}</div>
                        <div className="fm-msw-note">{row.note}</div>
                      </div>
                      <span className="fm-speed-badge">{row.badge}</span>
                    </div>

                    <div className="fm-dual-bars">
                      <div className="fm-dual-track">
                        <span className="fm-dual-lbl is-ferri">ferrimock</span>
                        <div className="fm-dual-rail">
                          <div
                            className="fm-dual-fill is-ferri"
                            style={{ width: `${row.ferriPct}%` }}
                          />
                        </div>
                        <span className="fm-dual-val is-ferri">
                          {row.ferriLabel}
                        </span>
                      </div>

                      <div className="fm-dual-track">
                        <span className="fm-dual-lbl">MSW 2</span>
                        <div className="fm-dual-rail">
                          <div
                            className="fm-dual-fill is-msw"
                            style={{ width: `${row.mswPct}%` }}
                          />
                        </div>
                        <span className="fm-dual-val">{row.mswLabel}</span>
                      </div>
                    </div>
                  </div>
                ))}
              </div>
            )}

            {tab === 'rust' && (
              <div className="fm-crit-list">
                {CRITERION_ROWS.map((row) => {
                  const pct = Math.max(4, Math.round((row.ns / maxNs) * 100));
                  return (
                    <div key={row.label} className="fm-crit-row">
                      <span className="fm-crit-tier">{row.tier}</span>
                      <span className="fm-crit-name">{row.label}</span>
                      <div className="fm-dual-rail">
                        <div
                          className="fm-dual-fill is-ferri"
                          style={{ width: `${pct}%` }}
                        />
                      </div>
                      <span className="fm-crit-ns">{row.display}</span>
                      <span className="fm-crit-tput">{row.throughput}</span>
                    </div>
                  );
                })}
              </div>
            )}

            {tab === 'har' && (
              <div className="fm-har-layout">
                <div className="fm-har-panel">
                  <h3 className="fm-har-panel-title">
                    Turning a recording into mocks
                  </h3>
                  <div className="fm-har-rows">
                    {HAR_ROWS.map((row) => (
                      <div key={row.entries}>
                        <div className="fm-har-row-head">
                          <span className="fm-har-entries">{row.entries}</span>
                          <span className="fm-har-metrics">
                            <span className="fm-har-ms">{row.latency}</span>
                            <span className="fm-har-rate">
                              {row.throughput}
                            </span>
                          </span>
                        </div>
                        <div className="fm-dual-rail">
                          <div
                            className="fm-dual-fill is-ferri"
                            style={{ width: `${row.pct}%` }}
                          />
                        </div>
                      </div>
                    ))}
                  </div>
                </div>

                <div className="fm-footprint-stack">
                  <div className="fm-footprint-card">
                    <div className="fm-footprint-num">~100 crates</div>
                    <h3 className="fm-footprint-title">
                      The engine alone, for Rust projects
                    </h3>
                    <p className="fm-footprint-desc">
                      With <code>--no-default-features --features engine</code>.
                      Recordings, images, servers and MCP are features you add.
                    </p>
                  </div>

                  <div className="fm-footprint-card is-violet">
                    <div className="fm-footprint-num">2.3 MB</div>
                    <h3 className="fm-footprint-title">
                      The engine for browsers, compressed
                    </h3>
                    <p className="fm-footprint-desc">
                      Fetched when <code>worker.start()</code> is called, in
                      development only. It is not part of what you ship.
                    </p>
                  </div>
                </div>
              </div>
            )}

            {tab === 'compare' && (
              <div className="fm-matrix-wrap">
                <table className="fm-matrix-table">
                  <thead>
                    <tr>
                      <th>Capability</th>
                      <th className="is-ferri">ferrimock</th>
                      <th>MSW</th>
                      <th>WireMock</th>
                      <th>Prism</th>
                      <th>Schemathesis</th>
                    </tr>
                  </thead>
                  <tbody>
                    {MATRIX_ROWS.map((row) => (
                      <tr key={row.feature}>
                        <td className="fm-matrix-feat">{row.feature}</td>
                        <td className="is-ferri">
                          {renderMatrixCell(row.ferrimock)}
                        </td>
                        <td>{renderMatrixCell(row.msw)}</td>
                        <td>{renderMatrixCell(row.wiremock)}</td>
                        <td>{renderMatrixCell(row.prism)}</td>
                        <td>{renderMatrixCell(row.schemathesis)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>

          <div className="fm-lab-footer">
            <p className="fm-lab-footnote">
              Every benchmark is in the repository: <code>benchmarks/</code> and{' '}
              <code>cargo bench</code>.
            </p>
            <div className="fm-lab-links">
              <Link href="/comparison/benchmarks" className="fm-lab-link">
                Method and all numbers <span aria-hidden="true">→</span>
              </Link>
              <Link href="/guide/from-msw" className="fm-lab-link">
                Coming from MSW <span aria-hidden="true">→</span>
              </Link>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
