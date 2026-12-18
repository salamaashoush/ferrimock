import { withBase } from '@rspress/core/runtime';
import { Link } from '@rspress/core/theme';
import { useState } from 'react';
import { CLI_QUICK_TABS, ECOSYSTEM_CARDS } from '../data/landingData';
import { CodeView } from './CodeView';

export function EcosystemSection() {
  const [activeTabId, setActiveTabId] = useState(CLI_QUICK_TABS[0].id);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [codeCopied, setCodeCopied] = useState(false);

  const activeTab =
    CLI_QUICK_TABS.find((t) => t.id === activeTabId) ?? CLI_QUICK_TABS[0];

  const llmsTxtPath = withBase('/llms.txt');
  const llmsFullTxtPath = withBase('/llms-full.txt');

  const copyResourceUrl = (id: string, relativePath: string) => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      const origin =
        typeof window !== 'undefined' && window.location?.origin
          ? window.location.origin
          : 'https://salamaashoush.github.io';
      void navigator.clipboard.writeText(`${origin}${relativePath}`);
      setCopiedId(id);
      window.setTimeout(() => setCopiedId(null), 1800);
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
    <section className="fm-section" id="ecosystem">
      <div className="fm-container">
        <div className="fm-section-header">
          <span className="fm-eyebrow">
            The Ferri Testing Family &amp; AI-Ready Docs
          </span>
          <h2 className="fm-section-title">
            Forged to work standalone — or seamlessly inside{' '}
            <code>ferridriver</code> &amp; <code>ferricheck</code>.
          </h2>
          <p className="fm-section-desc">
            Use <code>ferrimock</code> as your standalone CLI proxy, MSW
            replacement, or Playwright fixture — or compose it with its sibling
            Rust-native browser and QA tools, backed by machine-readable{' '}
            <code>llms.txt</code> docs for coding agents.
          </p>
        </div>

        {/* 3-Column Sibling Family Grid */}
        <div className="fm-fw-grid">
          {ECOSYSTEM_CARDS.map((card) => (
            <Link key={card.name} href={card.href} className="fm-fw-card">
              <div className="fm-fw-top">
                <span className="fm-fw-badge">{card.badge}</span>
                <span className="fm-fw-category">{card.role}</span>
              </div>
              <div className="fm-fw-title-row">
                <h3 className="fm-fw-name">{card.name}</h3>
                <span className="fm-fw-arrow" aria-hidden="true">
                  →
                </span>
              </div>
              <p className="fm-fw-summary">{card.summary}</p>
            </Link>
          ))}
        </div>

        {/* Agent-Friendly Docs + Quick CLI / Playwright Terminal */}
        <div className="fm-llm-split">
          <div className="fm-llm-cards">
            <div className="fm-llm-card">
              <div className="fm-llm-card-top">
                <div>
                  <div className="fm-llm-badge">AGENT INDEX</div>
                  <h3 className="fm-llm-card-title">/llms.txt</h3>
                </div>
                <div className="fm-llm-card-actions">
                  <button
                    type="button"
                    className={`fm-copy-btn${copiedId === 'llms' ? ' is-copied' : ''}`}
                    onClick={() => copyResourceUrl('llms', llmsTxtPath)}
                  >
                    {copiedId === 'llms' ? 'Copied URL' : 'Copy URL'}
                  </button>
                  <a
                    href={llmsTxtPath}
                    target="_blank"
                    rel="noreferrer"
                    className="fm-open-link"
                  >
                    Open ↗
                  </a>
                </div>
              </div>
              <p className="fm-llm-card-desc">
                Concise Markdown sitemap indexing every protocol guide, formal
                verification oracle, CLI flag, and SDK reference.
              </p>
            </div>

            <div className="fm-llm-card">
              <div className="fm-llm-card-top">
                <div>
                  <div className="fm-llm-badge">FULL CORPUS</div>
                  <h3 className="fm-llm-card-title">/llms-full.txt</h3>
                </div>
                <div className="fm-llm-card-actions">
                  <button
                    type="button"
                    className={`fm-copy-btn${copiedId === 'llms-full' ? ' is-copied' : ''}`}
                    onClick={() =>
                      copyResourceUrl('llms-full', llmsFullTxtPath)
                    }
                  >
                    {copiedId === 'llms-full' ? 'Copied URL' : 'Copy URL'}
                  </button>
                  <a
                    href={llmsFullTxtPath}
                    target="_blank"
                    rel="noreferrer"
                    className="fm-open-link"
                  >
                    Open ↗
                  </a>
                </div>
              </div>
              <p className="fm-llm-card-desc">
                Complete Ferrimock documentation bundled into a single clean
                Markdown file for Claude, Cursor, Windsurf, or RAG pipelines.
              </p>
            </div>

            <div className="fm-llm-card">
              <div className="fm-llm-card-top">
                <div>
                  <div className="fm-llm-badge">EVERY DOC PAGE</div>
                  <h3 className="fm-llm-card-title">Per-Page Markdown</h3>
                </div>
                <Link href="/guide/quickstart" className="fm-open-link">
                  Try it →
                </Link>
              </div>
              <p className="fm-llm-card-desc">
                One-click <strong>Copy Markdown</strong> and{' '}
                <strong>Open in ChatGPT &amp; Claude</strong> buttons sit right
                beside every documentation page title.
              </p>
            </div>
          </div>

          <div className="fm-mcp-panel">
            <div className="fm-terminal fm-terminal-compact">
              <div className="fm-terminal-bar">
                <div
                  className="fm-terminal-tabs"
                  role="tablist"
                  aria-label="Quickstart workflows"
                >
                  {CLI_QUICK_TABS.map((tab) => {
                    const isActive = tab.id === activeTab.id;
                    return (
                      <button
                        key={tab.id}
                        type="button"
                        role="tab"
                        aria-selected={isActive}
                        className={`fm-terminal-tab${isActive ? ' is-active' : ''}`}
                        onClick={() => {
                          setActiveTabId(tab.id);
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
                >
                  {codeCopied ? 'Copied' : 'Copy'}
                </button>
              </div>

              <div className="fm-terminal-subbar">
                <span className="fm-terminal-file">{activeTab.filename}</span>
                <span className="fm-terminal-lang">{activeTab.language}</span>
              </div>

              <div className="fm-terminal-body fm-terminal-body-mcp">
                <CodeView
                  code={activeTab.code}
                  language={activeTab.language}
                  showLineNumbers={false}
                />
              </div>

              <div className="fm-mcp-footer">
                <span>
                  <code>ferrimock</code> · <code>@ferrimock/playwright</code> ·{' '}
                  <code>ferrimock-cli</code>
                </span>
                <Link href="/cli/reference" className="fm-mcp-link">
                  Full CLI Reference →
                </Link>
              </div>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
