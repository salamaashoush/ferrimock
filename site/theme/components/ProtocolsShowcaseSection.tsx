import { Link } from '@rspress/core/theme';
import { useState } from 'react';
import { PROTOCOL_ITEMS } from '../data/landingData';
import { CodeView } from './CodeView';

export function ProtocolsShowcaseSection() {
  const [activeId, setActiveId] = useState(PROTOCOL_ITEMS[0].id);
  const [activeCodeTabId, setActiveCodeTabId] = useState<string>(
    PROTOCOL_ITEMS[0].codeTabs[0].id,
  );
  const [copied, setCopied] = useState(false);

  const activeProtocol =
    PROTOCOL_ITEMS.find((item) => item.id === activeId) ?? PROTOCOL_ITEMS[0];

  const activeCodeTab =
    activeProtocol.codeTabs.find((tab) => tab.id === activeCodeTabId) ??
    activeProtocol.codeTabs[0];

  const handleCopy = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard.writeText(activeCodeTab.code);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    }
  };

  return (
    <section className="fm-section" id="protocols">
      <div className="fm-container">
        <div className="fm-section-header">
          <span className="fm-eyebrow">
            One 3-Verb Grammar · Four Protocols
          </span>
          <h2 className="fm-section-title">
            HTTP, GraphQL, MCP &amp; AI streams — identical ergonomics
            everywhere.
          </h2>
          <p className="fm-section-desc">
            Every protocol compiles into the same wait-free Rust matcher with
            <code>match.*</code>, <code>response.*</code>, and{' '}
            <code>serve:</code>. Author mocks once in YAML or TypeScript and run
            them in CLI servers, Node/Bun tests, Playwright, or embedded Rust.
          </p>
        </div>

        <div
          className="fm-surface-selectors"
          role="tablist"
          aria-label="First-class ferrimock protocols"
        >
          {PROTOCOL_ITEMS.map((item) => {
            const isActive = item.id === activeProtocol.id;
            return (
              <button
                key={item.id}
                type="button"
                role="tab"
                aria-selected={isActive}
                className={`fm-surface-card${isActive ? ' is-active' : ''}`}
                onClick={() => {
                  setActiveId(item.id);
                  setActiveCodeTabId(item.codeTabs[0].id);
                  setCopied(false);
                }}
              >
                <span className="fm-surface-eyebrow">{item.eyebrow}</span>
                <span className="fm-surface-title">{item.title}</span>
                <span className="fm-surface-tagline">{item.tagline}</span>
              </button>
            );
          })}
        </div>

        <div className="fm-surface-drawer" role="tabpanel">
          <div className="fm-surface-info">
            <div className="fm-surface-drawer-head">
              <span className="fm-eyebrow">{activeProtocol.eyebrow}</span>
              <h3 className="fm-surface-drawer-title">
                {activeProtocol.title}
              </h3>
              <p className="fm-surface-drawer-desc">
                {activeProtocol.description}
              </p>
            </div>

            <ul className="fm-check-list">
              {activeProtocol.highlights.map((point) => (
                <li key={point}>
                  <span className="fm-check-mark" aria-hidden="true">
                    ✓
                  </span>
                  <span>{point}</span>
                </li>
              ))}
            </ul>

            <div className="fm-surface-cli">
              <span className="fm-terminal-prompt">$</span>
              <code>{activeCodeTab.cliCommand}</code>
            </div>

            <div className="fm-surface-links">
              {activeProtocol.links.map((link) => (
                <Link
                  key={link.href}
                  href={link.href}
                  className="fm-inline-link"
                >
                  {link.label}
                  <span aria-hidden="true">→</span>
                </Link>
              ))}
            </div>
          </div>

          <div className="fm-surface-code">
            <div className="fm-code-chrome fm-code-chrome-tabs">
              <div
                className="fm-code-tabs"
                role="tablist"
                aria-label={`${activeProtocol.title} syntax`}
              >
                {activeProtocol.codeTabs.map((tab) => {
                  const isTabActive = tab.id === activeCodeTab.id;
                  return (
                    <button
                      key={tab.id}
                      type="button"
                      role="tab"
                      aria-selected={isTabActive}
                      className={`fm-code-tab${isTabActive ? ' is-active' : ''}`}
                      onClick={() => {
                        setActiveCodeTabId(tab.id);
                        setCopied(false);
                      }}
                    >
                      {tab.label}
                    </button>
                  );
                })}
              </div>
              <button
                type="button"
                className={`fm-copy-btn fm-copy-btn-dark${copied ? ' is-copied' : ''}`}
                onClick={handleCopy}
                aria-label="Copy protocol example"
              >
                {copied ? 'Copied' : 'Copy'}
              </button>
            </div>

            <div className="fm-terminal-subbar">
              <span className="fm-terminal-file">{activeCodeTab.filename}</span>
              <span className="fm-terminal-lang">{activeCodeTab.language}</span>
            </div>

            <div className="fm-code-scroll">
              <CodeView
                code={activeCodeTab.code}
                language={activeCodeTab.language}
              />
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
