import { Link } from '@rspress/core/theme';
import { useState } from 'react';
import {
  VERIFY_CASES,
  VERIFY_STRIP_ITEMS,
  type VerifyCase,
} from '../data/landingData';
import { CodeView } from './CodeView';

const BFS_STEPS = [
  {
    step: '1',
    req: 'POST /orders',
    body: '{"total":1}',
    transition: 'draft → created',
    bad: false,
  },
  {
    step: '2',
    req: 'POST /orders/1/ship',
    body: '—',
    transition: 'created → shipped',
    bad: false,
  },
  {
    step: '3',
    req: 'POST /orders/1/cancel',
    body: '—',
    transition: 'shipped → cancelled',
    bad: true,
  },
];

const MCP_CHECKS = [
  { id: 'MCP-01', name: 'Lifecycle & version', status: 'pass' as const },
  { id: 'MCP-02', name: 'Streamable HTTP framing', status: 'pass' as const },
  { id: 'MCP-03', name: 'Session & DELETE UAF', status: 'pass' as const },
  { id: 'MCP-05', name: 'Draft 2020-12 schemas', status: 'pass' as const },
  { id: 'MCP-08', name: 'Tool rug-pull detected', status: 'fail' as const },
  { id: 'V080', name: 'If-Match 412 CAS race', status: 'fail' as const },
];

function VerifyProofPanel({ id }: { id: VerifyCase['id'] }) {
  if (id === 'shadowing') {
    return (
      <div className="fm-telemetry-panel">
        <div className="fm-telemetry-bar">
          <span className="fm-telemetry-title">SFA Routing Lattice Proof</span>
          <span className="fm-telemetry-pill is-fail">
            ERROR V002 · Dead Mock Proved
          </span>
        </div>

        <div className="fm-telemetry-body">
          <div className="fm-proof-alert is-fail">
            <div className="fm-proof-alert-head">
              <span className="fm-proof-code">V002</span>
              <span className="fm-proof-title">
                export-users is 100% shadowed by get-user
              </span>
            </div>
            <p className="fm-proof-desc">
              Symbolic Finite Automaton intersection proved{' '}
              <code>L(export-users) ⊆ L(get-user)</code> at higher priority (10
              &gt; 5).
            </p>
          </div>

          <div className="fm-witness-box">
            <div className="fm-witness-label">
              Self-Verified Counterexample Witness
            </div>
            <div className="fm-witness-line">
              <span className="fm-witness-method">GET</span>
              <code>/api/users/export</code>
            </div>
            <div className="fm-witness-meta">
              <span>
                Intercepted by: <strong>get-user</strong> (
                <code>/api/users/:id</code>)
              </span>
              <span>
                Capture: <code>id = &quot;export&quot;</code>
              </span>
            </div>
          </div>

          <div className="fm-witness-fix">
            <span className="fm-witness-fix-tag">FIX</span>
            <span>
              Raise <code>export-users</code> priority above <code>10</code> or
              constrain <code>:id</code> with a numeric pattern.
            </span>
          </div>
        </div>

        <div className="fm-telemetry-footer">
          <span>ferrimock-verify · sfa + lattice</span>
          <span>Replayed &amp; confirmed against live ArcSwap router</span>
        </div>
      </div>
    );
  }

  if (id === 'tefsm') {
    return (
      <div className="fm-telemetry-panel">
        <div className="fm-telemetry-bar">
          <span className="fm-telemetry-title">TEFSM Model Checker</span>
          <span className="fm-telemetry-pill is-fail">
            ERROR V034 · 3 Minimal BFS Steps
          </span>
        </div>

        <div className="fm-telemetry-body">
          <div className="fm-telemetry-subhead">
            <span>Invariant: shipped-never-cancelled</span>
            <span>Guard body synthesized</span>
          </div>

          <div className="fm-bfs-table">
            <div className="fm-bfs-row fm-bfs-head">
              <span>#</span>
              <span>Request &amp; Witness Body</span>
              <span>State</span>
            </div>
            {BFS_STEPS.map((row) => (
              <div
                key={row.step}
                className={`fm-bfs-row${row.bad ? ' is-violation' : ''}`}
              >
                <span className="fm-bfs-step">{row.step}</span>
                <span className="fm-bfs-req">
                  <code>{row.req}</code>
                  {row.body !== '—' && (
                    <span className="fm-bfs-body">{row.body}</span>
                  )}
                </span>
                <span className="fm-bfs-state">{row.transition}</span>
              </div>
            ))}
          </div>

          <div className="fm-witness-fix">
            <span className="fm-witness-fix-tag">REPRO</span>
            <span>
              <code>--export-repro curl</code> wrote runnable 3-request script{' '}
              <code>repro-V034.sh</code> (also supports Rust &amp; TS).
            </span>
          </div>
        </div>

        <div className="fm-telemetry-footer">
          <span>ferrimock-verify · tefsm + schema_witness</span>
          <span>Synthesized {`{"total":1}`} for guard body.total &gt; 0</span>
        </div>
      </div>
    );
  }

  if (id === 'taint') {
    return (
      <div className="fm-telemetry-panel">
        <div className="fm-telemetry-bar">
          <span className="fm-telemetry-title">Offline Trace RV Monitor</span>
          <span className="fm-telemetry-pill is-fail">
            ERROR V062 · Cross-Origin Exfiltration
          </span>
        </div>

        <div className="fm-telemetry-body">
          <div className="fm-proof-alert is-fail">
            <div className="fm-proof-alert-head">
              <span className="fm-proof-code">V062</span>
              <span className="fm-proof-title">
                Bearer secret leaked to third-party analytics origin
              </span>
            </div>
            <p className="fm-proof-desc">
              Token minted on <code>api.acme.internal</code> reappeared
              Base64-encoded inside query parameter <code>?ctx=</code> on an
              untrusted host.
            </p>
          </div>

          <div className="fm-dominator-box">
            <div className="fm-dominator-label">Taint Propagation Chain</div>
            <div className="fm-dominator-chain">
              <span className="fm-dominator-step">
                <span className="fm-dominator-node">api.acme.internal</span>
                <span className="fm-dominator-arrow" aria-hidden="true">
                  →
                </span>
              </span>
              <span className="fm-dominator-step">
                <span className="fm-dominator-node">base64(sk_live_…)</span>
                <span className="fm-dominator-arrow" aria-hidden="true">
                  →
                </span>
              </span>
              <span className="fm-dominator-step">
                <span className="fm-dominator-node is-leak">
                  cdn.telemetry-tracker.io
                </span>
              </span>
            </div>
          </div>

          <div className="fm-witness-fix">
            <span className="fm-witness-fix-tag">SARIF</span>
            <span>
              Detects raw, Base64, URL-encoded &amp; hex secret exfiltration
              across HAR traces deterministically.
            </span>
          </div>
        </div>

        <div className="fm-telemetry-footer">
          <span>ferrimock-verify · trace_rv</span>
          <span>Offline HAR verification · zero live network required</span>
        </div>
      </div>
    );
  }

  return (
    <div className="fm-telemetry-panel">
      <div className="fm-telemetry-bar">
        <span className="fm-telemetry-title">
          MCP-01..09 &amp; WGL Linearizability
        </span>
        <span className="fm-telemetry-pill is-fail">
          MCP-08 Rug-Pull · V080 CAS Race
        </span>
      </div>

      <div className="fm-telemetry-body">
        <div className="fm-audit-grid">
          {MCP_CHECKS.map((chk) => (
            <div
              key={chk.id}
              className={`fm-audit-row${chk.status === 'fail' ? ' is-fail' : ''}`}
            >
              <span
                className={`fm-audit-mark is-${chk.status}`}
                aria-hidden="true"
              >
                {chk.status === 'pass' ? '✓' : '✗'}
              </span>
              <span className="fm-audit-id">{chk.id}</span>
              <span className="fm-audit-cat">{chk.name}</span>
            </div>
          ))}
        </div>

        <div className="fm-wgl-box">
          <div className="fm-dominator-label">
            V080 · WGL Concurrent History (If-Match 412 CAS)
          </div>
          <pre className="fm-wgl-ascii">
            {`T1 |── PUT /doc/1 If-Match:"v1" ──▶ 200 (v2) ──|
T2   |── PUT /doc/1 If-Match:"v1" ────▶ 200 (v2) ──|  ← V080 NON-LINEARIZABLE (expected 412)`}
          </pre>
        </div>
      </div>

      <div className="fm-telemetry-footer">
        <span>ferrimock-verify · mcp_oracle + linearizability</span>
        <span>Catches dynamic tool-schema rug-pulls &amp; lost updates</span>
      </div>
    </div>
  );
}

export function FormalVerificationSection() {
  const [activeId, setActiveId] = useState<VerifyCase['id']>(
    VERIFY_CASES[0].id,
  );
  const [copied, setCopied] = useState(false);

  const activeCase =
    VERIFY_CASES.find((c) => c.id === activeId) ?? VERIFY_CASES[0];

  const handleCopy = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard.writeText(activeCase.sourceCode);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    }
  };

  return (
    <section className="fm-section fm-section-alt" id="formal-verification">
      <div className="fm-container">
        <div className="fm-section-header">
          <span className="fm-eyebrow">
            Pure-Rust Formal Verification · Zero Z3
          </span>
          <h2 className="fm-section-title">
            Prove your mocks, state machines &amp; MCP servers before tests ever
            flake.
          </h2>
          <p className="fm-section-desc">
            <code>ferrimock check</code> pairs a Symbolic Finite Automaton
            routing lattice, explicit-state TEFSM model checker, offline HAR
            runtime monitor, Wing-Gong-Lowe linearizability verifier, and{' '}
            <code>MCP-01..09</code> / LLM SSE oracles — compiled into one
            pure-Rust binary with zero C++ dependencies.
          </p>
        </div>

        <div
          className="fm-diag-tabs"
          role="tablist"
          aria-label="Formal verification bug classes"
        >
          {VERIFY_CASES.map((item) => {
            const isActive = item.id === activeCase.id;
            return (
              <button
                key={item.id}
                type="button"
                role="tab"
                aria-selected={isActive}
                className={`fm-diag-tab${isActive ? ' is-active' : ''}`}
                onClick={() => {
                  setActiveId(item.id);
                  setCopied(false);
                }}
              >
                <span className="fm-diag-tab-top">
                  <span className="fm-diag-tab-code">{item.code}</span>
                  <span className="fm-diag-tab-badge">{item.badge}</span>
                </span>
                <span className="fm-diag-tab-label">{item.label}</span>
              </button>
            );
          })}
        </div>

        <div className="fm-diag-split" role="tabpanel">
          {/* Left: Spec / CLI Input */}
          <div className="fm-terminal fm-terminal-compact">
            <div className="fm-terminal-bar">
              <div className="fm-terminal-dots" aria-hidden="true">
                <span />
                <span />
                <span />
              </div>
              <span className="fm-terminal-file">{activeCase.filename}</span>
              <button
                type="button"
                className={`fm-copy-btn fm-copy-btn-dark${copied ? ' is-copied' : ''}`}
                onClick={handleCopy}
                aria-label="Copy verification example"
              >
                {copied ? 'Copied' : 'Copy'}
              </button>
            </div>
            <div className="fm-terminal-subbar">
              <span className="fm-terminal-file">$ {activeCase.cliCmd}</span>
              <span className="fm-terminal-lang">{activeCase.language}</span>
            </div>
            <div className="fm-terminal-body fm-terminal-body-diag">
              <CodeView
                code={activeCase.sourceCode}
                language={activeCase.language}
              />
            </div>
          </div>

          {/* Right: Bespoke Formal Proof Counterexample Panel */}
          <VerifyProofPanel id={activeCase.id} />
        </div>

        <div className="fm-devtools-strip">
          {VERIFY_STRIP_ITEMS.map((item) => (
            <div key={item.title} className="fm-devtools-card">
              <span className="fm-devtools-eyebrow">{item.eyebrow}</span>
              <h3 className="fm-devtools-title">{item.title}</h3>
              <p className="fm-devtools-desc">{item.description}</p>
            </div>
          ))}
        </div>

        <div className="fm-diag-links">
          <Link href="/verify/overview" className="fm-inline-link">
            Explore ferrimock check overview
            <span aria-hidden="true">→</span>
          </Link>
          <Link href="/verify/static-proofs" className="fm-inline-link">
            SFA Routing Lattice &amp; UNSAT
            <span aria-hidden="true">→</span>
          </Link>
          <Link href="/verify/model-checking" className="fm-inline-link">
            TEFSM Model Checking
            <span aria-hidden="true">→</span>
          </Link>
          <Link href="/verify/trace-and-live" className="fm-inline-link">
            Trace RV &amp; Linearizability
            <span aria-hidden="true">→</span>
          </Link>
        </div>
      </div>
    </section>
  );
}
