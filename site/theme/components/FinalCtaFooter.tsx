import { withBase } from '@rspress/core/runtime';
import { Link } from '@rspress/core/theme';
import { useState } from 'react';

const CLOSING_STYLES = `
.fm-close-wrap {
  border-top: 1px solid var(--fm-border, rgba(148, 163, 184, 0.16));
  background: var(--fm-bg, transparent);
}

.fm-close-cta {
  padding: 56px 0 40px;
}

.fm-close-strip {
  position: relative;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 24px 32px;
  padding: 32px 36px;
  border-radius: 18px;
  background:
    radial-gradient(ellipse 60% 100% at 100% 0%, rgba(34, 211, 238, 0.13), transparent 70%),
    radial-gradient(ellipse 55% 100% at 0% 100%, rgba(16, 185, 129, 0.14), transparent 70%),
    linear-gradient(155deg, #0c1426 0%, #070c17 100%);
  border: 1px solid rgba(16, 185, 129, 0.34);
  box-shadow:
    0 24px 56px -28px rgba(2, 6, 23, 0.8),
    0 0 0 1px rgba(34, 211, 238, 0.12) inset;
  color: #f8fafc;
}

.fm-close-copy {
  max-width: 580px;
}

.fm-close-eyebrow {
  display: inline-block;
  font-family: var(--rp-font-family-mono);
  font-size: 0.7rem;
  font-weight: 700;
  letter-spacing: 0.11em;
  text-transform: uppercase;
  color: #34d399;
  margin-bottom: 8px;
}

.fm-close-title {
  font-family: var(--fm-font-display, var(--rp-font-family-base));
  font-size: clamp(1.45rem, 2.5vw, 1.98rem);
  font-weight: 750;
  line-height: 1.15;
  letter-spacing: -0.03em;
  color: #f8fafc;
  margin: 0 0 10px;
}

.fm-close-sub {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
}

.fm-close-cmd {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 6px 10px 6px 12px;
  border-radius: 8px;
  background: rgba(2, 6, 23, 0.7);
  border: 1px solid rgba(148, 163, 184, 0.2);
  font-family: var(--rp-font-family-mono);
  font-size: 0.76rem;
  color: #e2e8f0;
}

.fm-close-prompt {
  color: #10b981;
  user-select: none;
}

.fm-close-copybtn {
  border: 1px solid rgba(148, 163, 184, 0.22);
  background: rgba(15, 23, 42, 0.85);
  color: #cbd5e1;
  font-family: var(--rp-font-family-mono);
  font-size: 0.68rem;
  font-weight: 600;
  padding: 3px 8px;
  border-radius: 5px;
  cursor: pointer;
  transition: border-color 0.15s ease, color 0.15s ease;
}

.fm-close-copybtn:hover {
  border-color: rgba(34, 211, 238, 0.5);
  color: #67e8f9;
}

.fm-close-copybtn.is-copied {
  border-color: rgba(16, 185, 129, 0.55);
  color: #34d399;
}

.fm-close-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 12px;
}

.fm-close-btn-primary {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  height: 44px;
  padding: 0 22px;
  border-radius: 10px;
  font-size: 0.9rem;
  font-weight: 700;
  text-decoration: none;
  background: linear-gradient(135deg, #10b981 0%, #06b6d4 100%);
  color: #031512;
  border: 1px solid rgba(52, 211, 153, 0.6);
  box-shadow: 0 10px 26px -12px rgba(16, 185, 129, 0.72);
  transition: transform 0.15s ease, filter 0.15s ease;
}

.fm-close-btn-primary:hover {
  transform: translateY(-1px);
  filter: brightness(1.06);
  color: #031512;
}

.fm-close-btn-secondary {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  height: 44px;
  padding: 0 20px;
  border-radius: 10px;
  font-size: 0.9rem;
  font-weight: 600;
  text-decoration: none;
  background: rgba(15, 23, 42, 0.85);
  color: #e2e8f0;
  border: 1px solid rgba(148, 163, 184, 0.28);
  transition: border-color 0.15s ease, color 0.15s ease, background-color 0.15s ease;
}

.fm-close-btn-secondary:hover {
  border-color: rgba(34, 211, 238, 0.55);
  color: #67e8f9;
  background: rgba(15, 23, 42, 1);
}

.fm-close-footer {
  border-top: 1px solid var(--fm-border, rgba(148, 163, 184, 0.14));
  padding: 26px 0 38px;
}

.fm-close-footer-inner {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 18px 24px;
}

.fm-close-brand {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.fm-close-logo-light {
  display: block;
  height: 24px;
  width: auto;
}

.fm-close-logo-dark {
  display: none;
  height: 24px;
  width: auto;
}

html.dark .fm-close-logo-light,
html.rp-dark .fm-close-logo-light {
  display: none;
}

html.dark .fm-close-logo-dark,
html.rp-dark .fm-close-logo-dark {
  display: block;
}

.fm-close-legal {
  font-size: 0.78rem;
  color: var(--fm-ink-muted, #64748b);
  margin: 0;
}

.fm-close-nav {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 16px 20px;
}

.fm-close-nav-link {
  font-family: var(--rp-font-family-mono);
  font-size: 0.78rem;
  font-weight: 500;
  color: var(--fm-ink-muted, #64748b);
  text-decoration: none;
  transition: color 0.15s ease;
}

.fm-close-nav-link:hover {
  color: var(--fm-accent, #10b981);
}

@media (max-width: 720px) {
  .fm-close-strip {
    padding: 24px 20px;
  }
}
`;

export function FinalCtaFooter() {
  const [copied, setCopied] = useState(false);

  const logoLightSrc = withBase('/logo-light.svg');
  const logoDarkSrc = withBase('/logo-dark.svg');
  const llmsUrl = withBase('/llms.txt');
  const installCmd = 'cargo install ferrimock-cli';

  const handleCopyCmd = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard.writeText(installCmd);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    }
  };

  return (
    <div className="fm-close-wrap">
      <style>{CLOSING_STYLES}</style>

      <section className="fm-close-cta" aria-label="Get started">
        <div className="fm-container">
          <div className="fm-close-strip">
            <div className="fm-close-copy">
              <span className="fm-close-eyebrow">
                READY FOR DETERMINISTIC TESTS
              </span>
              <h2 className="fm-close-title">
                Stop debugging lying mocks. Prove your API contracts.
              </h2>
              <div className="fm-close-sub">
                <span className="fm-close-cmd">
                  <span className="fm-close-prompt" aria-hidden="true">
                    $
                  </span>
                  <span>{installCmd}</span>
                  <button
                    type="button"
                    className={`fm-close-copybtn${copied ? ' is-copied' : ''}`}
                    onClick={handleCopyCmd}
                    aria-label="Copy install command"
                  >
                    {copied ? 'Copied' : 'Copy'}
                  </button>
                </span>
              </div>
            </div>

            <div className="fm-close-actions">
              <Link href="/guide/quickstart" className="fm-close-btn-primary">
                Get Started <span aria-hidden="true">→</span>
              </Link>
              <Link href="/verify/overview" className="fm-close-btn-secondary">
                Explore ferrimock check
              </Link>
            </div>
          </div>
        </div>
      </section>

      <footer className="fm-close-footer">
        <div className="fm-container fm-close-footer-inner">
          <div className="fm-close-brand">
            <img
              src={logoLightSrc}
              alt="ferrimock"
              height={24}
              className="fm-close-logo-light"
            />
            <img
              src={logoDarkSrc}
              alt="ferrimock"
              height={24}
              className="fm-close-logo-dark"
            />
            <p className="fm-close-legal">
              MIT OR Apache-2.0 · © 2025–2026 ferrimock contributors.
            </p>
          </div>

          <nav className="fm-close-nav" aria-label="Footer navigation">
            <Link href="/guide/quickstart" className="fm-close-nav-link">
              Docs
            </Link>
            <Link href="/verify/overview" className="fm-close-nav-link">
              Verify
            </Link>
            <Link href="/comparison/benchmarks" className="fm-close-nav-link">
              Benchmarks
            </Link>
            <Link href="/cli/reference" className="fm-close-nav-link">
              CLI
            </Link>
            <a
              href={llmsUrl}
              target="_blank"
              rel="noreferrer"
              className="fm-close-nav-link"
            >
              llms.txt
            </a>
            <a
              href="https://crates.io/crates/ferrimock"
              target="_blank"
              rel="noreferrer"
              className="fm-close-nav-link"
            >
              crates.io
            </a>
            <a
              href="https://www.npmjs.com/package/ferrimock"
              target="_blank"
              rel="noreferrer"
              className="fm-close-nav-link"
            >
              npm
            </a>
            <a
              href="https://github.com/salamaashoush/ferrimock"
              target="_blank"
              rel="noreferrer"
              className="fm-close-nav-link"
            >
              GitHub
            </a>
          </nav>
        </div>
      </footer>
    </div>
  );
}
