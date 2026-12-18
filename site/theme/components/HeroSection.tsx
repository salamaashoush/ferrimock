import { Link } from '@rspress/core/theme';
import { useState } from 'react';
import { HERO_CODE_TABS, INSTALL_METHODS } from '../data/landingData';
import { CodeView } from './CodeView';

export function HeroSection() {
  const [installId, setInstallId] = useState(INSTALL_METHODS[0].id);
  const [installCopied, setInstallCopied] = useState(false);

  const [codeTabId, setCodeTabId] = useState(HERO_CODE_TABS[0].id);
  const [codeCopied, setCodeCopied] = useState(false);

  const activeInstall =
    INSTALL_METHODS.find((m) => m.id === installId) ?? INSTALL_METHODS[0];
  const activeTab =
    HERO_CODE_TABS.find((t) => t.id === codeTabId) ?? HERO_CODE_TABS[0];

  const handleCopyInstall = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard.writeText(activeInstall.command);
      setInstallCopied(true);
      window.setTimeout(() => setInstallCopied(false), 1800);
    }
  };

  const handleCopyCode = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard.writeText(activeTab.code);
      setCodeCopied(true);
      window.setTimeout(() => setCodeCopied(false), 1800);
    }
  };

  return (
    <section className="fm-hero" aria-label="Introduction">
      <div className="fm-hero-backdrop" aria-hidden="true">
        <div className="fm-hero-glow" />
        <div className="fm-hero-grid" />
      </div>

      <div className="fm-container fm-hero-inner">
        {/* Left Column — Editorial Pitch & Install Bar */}
        <div className="fm-hero-copy">
          <Link href="/verify/overview" className="fm-status-pill">
            <span className="fm-status-dot" aria-hidden="true" />
            <span className="fm-status-version">v0.11.0</span>
            <span className="fm-status-sep" aria-hidden="true">
              ·
            </span>
            <span>
              HTTP · GraphQL · MCP 2025-11-25 · AI SSE · Pure-Rust Verify
            </span>
            <span className="fm-status-arrow" aria-hidden="true">
              →
            </span>
          </Link>

          <h1 className="fm-hero-title">
            Declarative mocking &amp; formal verification,{' '}
            <span className="fm-hero-title-accent">forged in Rust.</span>
          </h1>

          <p className="fm-hero-lead">
            One unified 3-verb grammar — <code>match.*</code>,{' '}
            <code>response.*</code>, and <code>serve:</code> — running on a 102
            ns wait-free Rust core. Drop in for MSW at 8–12× the speed, stream
            wire-accurate LLM &amp; MCP responses, and prove route &amp;
            state-machine correctness with zero Z3 dependencies.
          </p>

          <div className="fm-hero-actions">
            <Link href="/guide/quickstart" className="fm-btn fm-btn-primary">
              Get Started
              <span aria-hidden="true">→</span>
            </Link>
            <Link href="/verify/overview" className="fm-btn fm-btn-secondary">
              Formal Verification
            </Link>
            <a
              href="https://github.com/salamaashoush/ferrimock"
              target="_blank"
              rel="noreferrer"
              className="fm-btn fm-btn-ghost"
            >
              GitHub
              <span aria-hidden="true">↗</span>
            </a>
          </div>

          {/* Interactive Tabbed Install Bar */}
          <div className="fm-install-box">
            <div className="fm-install-header">
              <div
                className="fm-install-tabs"
                role="tablist"
                aria-label="Install method"
              >
                {INSTALL_METHODS.map((method) => {
                  const isActive = method.id === activeInstall.id;
                  return (
                    <button
                      key={method.id}
                      type="button"
                      role="tab"
                      aria-selected={isActive}
                      className={`fm-install-tab${isActive ? ' is-active' : ''}`}
                      onClick={() => {
                        setInstallId(method.id);
                        setInstallCopied(false);
                      }}
                    >
                      {method.label}
                    </button>
                  );
                })}
              </div>
              <button
                type="button"
                className={`fm-copy-btn${installCopied ? ' is-copied' : ''}`}
                onClick={handleCopyInstall}
                aria-label="Copy install command"
              >
                {installCopied ? 'Copied' : 'Copy'}
              </button>
            </div>
            <div className="fm-install-cmd-row">
              <span className="fm-install-prompt" aria-hidden="true">
                $
              </span>
              <code className="fm-install-cmd">{activeInstall.command}</code>
            </div>
            <div className="fm-install-note">{activeInstall.note}</div>
          </div>
        </div>

        {/* Right Column — Forged Interactive Terminal Showcase */}
        <div className="fm-hero-terminal-wrap">
          <div className="fm-terminal">
            <div className="fm-terminal-bar">
              <div className="fm-terminal-dots" aria-hidden="true">
                <span />
                <span />
                <span />
              </div>

              <div
                className="fm-terminal-tabs"
                role="tablist"
                aria-label="Code examples"
              >
                {HERO_CODE_TABS.map((tab) => {
                  const isActive = tab.id === activeTab.id;
                  return (
                    <button
                      key={tab.id}
                      type="button"
                      role="tab"
                      aria-selected={isActive}
                      className={`fm-terminal-tab${isActive ? ' is-active' : ''}`}
                      onClick={() => {
                        setCodeTabId(tab.id);
                        setCodeCopied(false);
                      }}
                    >
                      {tab.label}
                    </button>
                  );
                })}
              </div>

              <button
                type="button"
                className={`fm-copy-btn fm-copy-btn-dark${codeCopied ? ' is-copied' : ''}`}
                onClick={handleCopyCode}
                aria-label="Copy code snippet"
              >
                {codeCopied ? 'Copied' : 'Copy'}
              </button>
            </div>

            <div className="fm-terminal-subbar">
              <span className="fm-terminal-file">{activeTab.filename}</span>
              <span className="fm-terminal-lang">{activeTab.language}</span>
            </div>

            <div className="fm-terminal-body">
              <CodeView code={activeTab.code} language={activeTab.language} />
            </div>

            <div className="fm-terminal-footer">
              <div className="fm-terminal-runline">
                <span className="fm-terminal-prompt">$</span>
                <span>{activeTab.terminalCmd}</span>
              </div>
              {activeTab.terminalLines.map((line) => (
                <div
                  key={line.text}
                  className={`fm-terminal-out fm-terminal-out-${line.tone ?? 'muted'}`}
                >
                  {line.text}
                </div>
              ))}
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
