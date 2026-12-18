import { withBase } from '@rspress/core/runtime';
import { Link } from '@rspress/core/theme';

export function FinalCtaFooter() {
  const iconSrc = withBase('/icon.svg');
  const llmsUrl = withBase('/llms.txt');

  return (
    <div className="fm-closing">
      <section className="fm-cta-section" aria-label="Get started">
        <div className="fm-container">
          <div className="fm-cta-box">
            <div className="fm-cta-copy">
              <span className="fm-eyebrow">Ship Verified Mocks Today</span>
              <h2 className="fm-cta-title">
                One grammar. Four protocols. Mathematically checked.
              </h2>
              <p className="fm-cta-desc">
                Install <code>ferrimock</code> in seconds — replace flaky mock
                servers, stream deterministic AI &amp; MCP fixtures, and verify
                every route and invariant in pure Rust.
              </p>
            </div>
            <div className="fm-cta-actions">
              <Link href="/guide/quickstart" className="fm-btn fm-btn-primary">
                Get Started
                <span aria-hidden="true">→</span>
              </Link>
              <Link href="/verify/overview" className="fm-btn fm-btn-secondary">
                Explore ferrimock check
              </Link>
            </div>
          </div>
        </div>
      </section>

      <footer className="fm-footer">
        <div className="fm-container fm-footer-inner">
          <div className="fm-footer-brand">
            <div className="fm-footer-logo-row">
              <img
                src={iconSrc}
                alt="ferrimock"
                width={26}
                height={26}
                className="fm-footer-icon"
              />
              <span className="fm-footer-name">ferrimock</span>
            </div>
            <p className="fm-footer-copy">
              Released under MIT OR Apache-2.0. © 2025–2026 ferrimock
              contributors.
            </p>
          </div>

          <nav className="fm-footer-links" aria-label="Footer navigation">
            <Link href="/guide/quickstart" className="fm-footer-link">
              Docs
            </Link>
            <Link href="/verify/overview" className="fm-footer-link">
              Verify
            </Link>
            <Link href="/comparison/benchmarks" className="fm-footer-link">
              Benchmarks
            </Link>
            <Link href="/cli/reference" className="fm-footer-link">
              CLI
            </Link>
            <a
              href={llmsUrl}
              target="_blank"
              rel="noreferrer"
              className="fm-footer-link"
            >
              llms.txt
            </a>
            <a
              href="https://crates.io/crates/ferrimock"
              target="_blank"
              rel="noreferrer"
              className="fm-footer-link"
            >
              crates.io
            </a>
            <a
              href="https://www.npmjs.com/package/ferrimock"
              target="_blank"
              rel="noreferrer"
              className="fm-footer-link"
            >
              npm
            </a>
            <a
              href="https://github.com/salamaashoush/ferrimock"
              target="_blank"
              rel="noreferrer"
              className="fm-footer-link"
            >
              GitHub
            </a>
          </nav>
        </div>
      </footer>
    </div>
  );
}
