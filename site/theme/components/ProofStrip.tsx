import { PROOF_METRICS } from '../data/landingData';

const TELEMETRY_STYLES = `
.fm-telem-strip {
  border-top: 1px solid var(--fm-border, rgba(148, 163, 184, 0.2));
  border-bottom: 1px solid var(--fm-border, rgba(148, 163, 184, 0.2));
  background: var(--fm-surface, #ffffff);
}

.fm-telem-grid {
  display: grid;
  grid-template-columns: repeat(5, minmax(0, 1fr));
}

.fm-telem-cell {
  position: relative;
  padding: 24px 18px;
  border-right: 1px solid var(--fm-border, rgba(148, 163, 184, 0.16));
  transition: background-color 0.16s ease;
}

.fm-telem-cell:first-child {
  padding-left: 0;
}

.fm-telem-cell:last-child {
  border-right: none;
  padding-right: 0;
}

.fm-telem-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 10px;
}

.fm-telem-index {
  font-family: var(--rp-font-family-mono);
  font-size: 0.66rem;
  font-weight: 700;
  letter-spacing: 0.12em;
  color: var(--fm-ink-subtle, #94a3b8);
}

.fm-telem-tick {
  width: 18px;
  height: 2px;
  border-radius: 999px;
  background: linear-gradient(
    90deg,
    var(--fm-accent, #10b981) 0%,
    var(--fm-cyan, #06b6d4) 100%
  );
  opacity: 0.72;
}

.fm-telem-value {
  font-family: var(--rp-font-family-mono);
  font-size: clamp(1.42rem, 2.2vw, 1.8rem);
  font-weight: 800;
  line-height: 1.1;
  letter-spacing: -0.04em;
  font-variant-numeric: tabular-nums;
  background: linear-gradient(
    96deg,
    var(--fm-accent, #059669) 0%,
    var(--fm-cyan, #0891b2) 100%
  );
  -webkit-background-clip: text;
  background-clip: text;
  color: transparent;
  margin-bottom: 6px;
}

html.dark .fm-telem-value,
html.rp-dark .fm-telem-value {
  background: linear-gradient(
    96deg,
    #34d399 0%,
    #22d3ee 100%
  );
  -webkit-background-clip: text;
  background-clip: text;
  color: transparent;
}

.fm-telem-label {
  font-family: var(--rp-font-family-mono);
  font-size: 0.72rem;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--fm-ink, #0f172a);
  margin-bottom: 5px;
}

.fm-telem-detail {
  font-family: var(--rp-font-family-mono);
  font-size: 0.73rem;
  line-height: 1.48;
  color: var(--fm-ink-muted, #64748b);
  margin: 0;
}

@media (max-width: 1040px) {
  .fm-telem-grid {
    grid-template-columns: repeat(3, minmax(0, 1fr));
  }
  .fm-telem-cell {
    padding: 20px 14px;
    border-bottom: 1px solid var(--fm-border, rgba(148, 163, 184, 0.16));
  }
  .fm-telem-cell:first-child {
    padding-left: 14px;
  }
  .fm-telem-cell:nth-child(3n) {
    border-right: none;
  }
}

@media (max-width: 640px) {
  .fm-telem-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  .fm-telem-cell:nth-child(3n) {
    border-right: 1px solid var(--fm-border, rgba(148, 163, 184, 0.16));
  }
  .fm-telem-cell:nth-child(2n),
  .fm-telem-cell:last-child {
    border-right: none;
  }
}
`;

export function ProofStrip() {
  return (
    <section
      className="fm-proof fm-telem-strip"
      aria-label="Verified performance and verification telemetry"
    >
      <style>{TELEMETRY_STYLES}</style>
      <div className="fm-container">
        <div className="fm-proof-grid fm-telem-grid">
          {PROOF_METRICS.map((metric) => (
            <div key={metric.label} className="fm-proof-cell fm-telem-cell">
              <div className="fm-telem-top" aria-hidden="true">
                <span className="fm-telem-index">{metric.index}</span>
                <span className="fm-telem-tick" />
              </div>
              <div className="fm-proof-value fm-telem-value">
                {metric.value}
              </div>
              <div className="fm-proof-label fm-telem-label">
                {metric.label}
              </div>
              <p className="fm-proof-detail fm-telem-detail">{metric.detail}</p>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}
