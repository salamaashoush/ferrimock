import { PROOF_METRICS } from '../data/landingData';

export function ProofStrip() {
  return (
    <section className="fm-proof" aria-label="Verified key metrics">
      <div className="fm-container">
        <div className="fm-proof-grid">
          {PROOF_METRICS.map((metric) => (
            <div key={metric.label} className="fm-proof-cell">
              <div className="fm-proof-value">{metric.value}</div>
              <div className="fm-proof-label">{metric.label}</div>
              <p className="fm-proof-detail">{metric.detail}</p>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}
