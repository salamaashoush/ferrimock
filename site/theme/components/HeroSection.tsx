import { Link } from '@rspress/core/theme';
import { useCallback, useEffect, useRef, useState } from 'react';
import {
  INSTALL_METHODS,
  WIRE_WORKBENCH_SCENARIOS,
  type WorkbenchScenario,
} from '../data/landingData';
import { CodeView } from './CodeView';
import { OrderFan } from './OrderFan';

type ScenarioId = WorkbenchScenario['id'];

const AI_STREAM_TOKENS = [
  'Checking ',
  'order ',
  '#42 ',
  'shipment ',
  'status ',
  'now.',
];

const AI_TOOL_DELTA_CHUNKS = ['{"env":"staging",', '"order":"ord_42"}'];

const ACCENT_HEX: Record<WorkbenchScenario['accentToken'], string> = {
  emerald: 'var(--fm-accent, #10b981)',
  cyan: 'var(--fm-cyan, #06b6d4)',
  violet: 'var(--fm-violet, #8b5cf6)',
  rose: 'var(--fm-rose, #f43f5e)',
  amber: 'var(--fm-amber, #f59e0b)',
};

const WORKBENCH_STYLES = `
.fm-hero-centered {
  position: relative;
  padding: 76px 0 64px;
  overflow: hidden;
}

.fm-hero-centered-backdrop {
  position: absolute;
  inset: 0;
  pointer-events: none;
  overflow: hidden;
}

.fm-hero-aurora {
  position: absolute;
  top: -210px;
  left: 50%;
  transform: translateX(-50%);
  width: 1180px;
  height: 520px;
  background:
    radial-gradient(ellipse 52% 48% at 38% 36%, rgba(16, 185, 129, 0.16) 0%, transparent 72%),
    radial-gradient(ellipse 48% 46% at 64% 38%, rgba(6, 182, 212, 0.14) 0%, transparent 74%);
  filter: blur(22px);
}

html.dark .fm-hero-aurora,
html.rp-dark .fm-hero-aurora {
  background:
    radial-gradient(ellipse 52% 48% at 38% 36%, rgba(16, 185, 129, 0.22) 0%, transparent 72%),
    radial-gradient(ellipse 48% 46% at 64% 38%, rgba(6, 182, 212, 0.18) 0%, transparent 74%);
}

.fm-hero-signal-grid {
  position: absolute;
  inset: 0;
  background-image:
    linear-gradient(to right, rgba(16, 185, 129, 0.055) 1px, transparent 1px),
    linear-gradient(to bottom, rgba(6, 182, 212, 0.05) 1px, transparent 1px);
  background-size: 44px 44px;
  mask-image: radial-gradient(ellipse 76% 58% at 50% 18%, #000 32%, transparent 94%);
  -webkit-mask-image: radial-gradient(ellipse 76% 58% at 50% 18%, #000 32%, transparent 94%);
}

.fm-hero-editorial {
  position: relative;
  z-index: 1;
  max-width: 860px;
  margin: 0 auto 42px;
  text-align: center;
  display: flex;
  flex-direction: column;
  align-items: center;
}

.fm-live-pill {
  display: inline-flex;
  align-items: center;
  gap: 9px;
  padding: 6px 15px;
  border-radius: 999px;
  border: 1px solid rgba(16, 185, 129, 0.34);
  background: var(--fm-surface, #ffffff);
  color: var(--fm-ink-muted, #475569);
  font-family: var(--rp-font-family-mono);
  font-size: 0.74rem;
  font-weight: 500;
  text-decoration: none;
  margin-bottom: 24px;
  box-shadow: 0 4px 18px -8px rgba(16, 185, 129, 0.32);
  transition: border-color 0.16s ease, transform 0.16s ease, box-shadow 0.16s ease;
}

.fm-live-pill:hover {
  border-color: var(--fm-accent, #10b981);
  transform: translateY(-1px);
  box-shadow: 0 8px 24px -10px rgba(16, 185, 129, 0.45);
}

.fm-live-dot {
  width: 8px;
  height: 8px;
  border-radius: 999px;
  background: var(--fm-accent, #10b981);
  box-shadow: 0 0 0 0 rgba(16, 185, 129, 0.55);
  animation: fm-wb-pulse 2.2s ease-out infinite;
  flex-shrink: 0;
}

.fm-hero-display {
  font-family: var(--fm-font-display, 'Outfit', 'Inter', system-ui, sans-serif);
  font-size: clamp(2.6rem, 5.2vw, 4.35rem);
  font-weight: 800;
  line-height: 1.04;
  letter-spacing: -0.04em;
  color: var(--fm-ink, #0f172a);
  margin: 0 0 20px;
}

.fm-hero-display-line {
  display: block;
}

.fm-hero-gradient {
  display: block;
  background: linear-gradient(
    96deg,
    var(--fm-accent, #10b981) 0%,
    #14b8a6 46%,
    var(--fm-cyan, #06b6d4) 100%
  );
  -webkit-background-clip: text;
  background-clip: text;
  color: transparent;
}

.fm-hero-subtitle {
  max-width: 720px;
  font-size: clamp(0.98rem, 1.35vw, 1.12rem);
  line-height: 1.66;
  color: var(--fm-ink-muted, #475569);
  margin: 0 0 28px;
}

.fm-hero-subtitle code {
  font-family: var(--rp-font-family-mono);
  font-size: 0.86em;
  padding: 2px 7px;
  border-radius: 6px;
  background: rgba(16, 185, 129, 0.1);
  color: var(--fm-accent, #059669);
  border: 1px solid rgba(16, 185, 129, 0.22);
}

html.dark .fm-hero-subtitle code,
html.rp-dark .fm-hero-subtitle code {
  color: #34d399;
  background: rgba(16, 185, 129, 0.14);
}

.fm-hero-cta-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: center;
  gap: 12px;
  margin-bottom: 26px;
}

.fm-cta-primary {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  height: 44px;
  padding: 0 22px;
  border-radius: 10px;
  font-size: 0.93rem;
  font-weight: 650;
  text-decoration: none;
  background: linear-gradient(135deg, var(--fm-accent, #10b981) 0%, #0d9488 100%);
  color: #031510;
  border: 1px solid rgba(16, 185, 129, 0.5);
  box-shadow: 0 1px 0 rgba(255, 255, 255, 0.25) inset, 0 10px 26px -12px rgba(16, 185, 129, 0.65);
  transition: transform 0.15s ease, filter 0.15s ease, box-shadow 0.15s ease;
}

.fm-cta-primary:hover {
  transform: translateY(-1px);
  filter: brightness(1.06);
  color: #031510;
  box-shadow: 0 1px 0 rgba(255, 255, 255, 0.3) inset, 0 14px 30px -12px rgba(16, 185, 129, 0.8);
}

.fm-cta-secondary {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  height: 44px;
  padding: 0 20px;
  border-radius: 10px;
  font-size: 0.92rem;
  font-weight: 600;
  text-decoration: none;
  background: var(--fm-surface, #ffffff);
  color: var(--fm-ink, #0f172a);
  border: 1px solid var(--fm-border-strong, rgba(148, 163, 184, 0.32));
  transition: border-color 0.15s ease, color 0.15s ease, transform 0.15s ease;
}

.fm-cta-secondary:hover {
  border-color: var(--fm-cyan, #06b6d4);
  color: var(--fm-cyan, #0891b2);
  transform: translateY(-1px);
}

.fm-cta-ghost {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  height: 44px;
  padding: 0 14px;
  border-radius: 10px;
  font-size: 0.91rem;
  font-weight: 600;
  text-decoration: none;
  color: var(--fm-ink-muted, #64748b);
  transition: color 0.15s ease, background-color 0.15s ease;
}

.fm-cta-ghost:hover {
  color: var(--fm-ink, #0f172a);
  background: var(--fm-surface-muted, rgba(148, 163, 184, 0.12));
}

/* Inline Segmented Install Command Bar */
.fm-install-strip {
  width: 100%;
  max-width: 780px;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}

.fm-install-bar {
  width: 100%;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 6px 8px 6px 6px;
  border-radius: 12px;
  border: 1px solid var(--fm-border-strong, rgba(148, 163, 184, 0.28));
  background: var(--fm-surface, #ffffff);
  box-shadow: 0 6px 24px -14px rgba(15, 23, 42, 0.18);
}

.fm-install-seg {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 3px;
  border-radius: 8px;
  background: var(--fm-surface-muted, rgba(15, 23, 42, 0.05));
  flex-shrink: 0;
}

.fm-install-seg-btn {
  border: none;
  background: transparent;
  color: var(--fm-ink-muted, #64748b);
  font-family: var(--rp-font-family-mono);
  font-size: 0.72rem;
  font-weight: 600;
  padding: 5px 9px;
  border-radius: 6px;
  cursor: pointer;
  white-space: nowrap;
  transition: background-color 0.15s ease, color 0.15s ease;
}

.fm-install-seg-btn:hover {
  color: var(--fm-ink, #0f172a);
}

.fm-install-seg-btn.is-active {
  background: var(--fm-surface, #ffffff);
  color: var(--fm-accent, #059669);
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.1);
}

html.dark .fm-install-seg-btn.is-active,
html.rp-dark .fm-install-seg-btn.is-active {
  background: rgba(16, 185, 129, 0.16);
  color: #34d399;
}

.fm-install-code-wrap {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 8px;
  overflow-x: auto;
  scrollbar-width: none;
  padding: 0 4px;
}

.fm-install-code-wrap::-webkit-scrollbar {
  display: none;
}

.fm-install-dollar {
  color: var(--fm-accent, #10b981);
  font-family: var(--rp-font-family-mono);
  font-weight: 700;
  font-size: 0.82rem;
  user-select: none;
}

.fm-install-text {
  font-family: var(--rp-font-family-mono);
  font-size: 0.8rem;
  color: var(--fm-ink, #0f172a);
  white-space: nowrap;
}

.fm-install-copy {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  height: 30px;
  padding: 0 12px;
  border-radius: 7px;
  border: 1px solid var(--fm-border-strong, rgba(148, 163, 184, 0.28));
  background: var(--fm-surface-muted, rgba(15, 23, 42, 0.04));
  color: var(--fm-ink-muted, #475569);
  font-family: var(--rp-font-family-mono);
  font-size: 0.72rem;
  font-weight: 600;
  cursor: pointer;
  flex-shrink: 0;
  transition: all 0.15s ease;
}

.fm-install-copy:hover {
  border-color: var(--fm-accent, #10b981);
  color: var(--fm-accent, #059669);
}

.fm-install-copy.is-copied {
  border-color: rgba(16, 185, 129, 0.55);
  background: rgba(16, 185, 129, 0.14);
  color: var(--fm-accent, #059669);
}

html.dark .fm-install-copy.is-copied,
html.rp-dark .fm-install-copy.is-copied {
  color: #34d399;
}

.fm-install-caption {
  font-size: 0.77rem;
  color: var(--fm-ink-subtle, #64748b);
  margin: 0;
}

/* ==========================================================================
   Live Wire Intercept & Proof Workbench (Always Dark Carbon Studio)
   ========================================================================== */
.fm-wb {
  position: relative;
  z-index: 1;
  border-radius: 16px;
  background: #0b0e14;
  border: 1px solid rgba(148, 163, 184, 0.18);
  box-shadow:
    0 32px 72px -28px rgba(2, 6, 23, 0.58),
    0 0 0 1px rgba(16, 185, 129, 0.12);
  overflow: hidden;
  color: #e2e8f0;
}

.fm-wb::before {
  content: '';
  display: block;
  height: 2px;
  width: 100%;
  background: linear-gradient(
    90deg,
    var(--fm-accent, #10b981) 0%,
    var(--fm-cyan, #06b6d4) 48%,
    var(--fm-violet, #8b5cf6) 80%,
    var(--fm-rose, #f43f5e) 100%
  );
}

.fm-wb-topbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 14px;
  background: #10151f;
  border-bottom: 1px solid rgba(148, 163, 184, 0.12);
  flex-wrap: wrap;
}

.fm-wb-left-chrome {
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0;
  flex-wrap: wrap;
}

.fm-wb-brand {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.68rem;
  font-weight: 700;
  letter-spacing: 0.1em;
  color: #94a3b8;
  padding-right: 10px;
  border-right: 1px solid rgba(148, 163, 184, 0.16);
}

.fm-wb-signal {
  width: 7px;
  height: 7px;
  border-radius: 999px;
  background: var(--fm-accent, #10b981);
  box-shadow: 0 0 8px var(--fm-accent, #10b981);
}

.fm-wb-tabs {
  display: flex;
  align-items: center;
  gap: 4px;
  overflow-x: auto;
  scrollbar-width: none;
}

.fm-wb-tabs::-webkit-scrollbar {
  display: none;
}

.fm-wb-tab {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  border: 1px solid transparent;
  background: transparent;
  color: #94a3b8;
  font-family: var(--rp-font-family-mono);
  font-size: 0.74rem;
  font-weight: 600;
  padding: 6px 11px;
  border-radius: 8px;
  cursor: pointer;
  white-space: nowrap;
  transition: all 0.15s ease;
}

.fm-wb-tab:hover {
  color: #f1f5f9;
  background: rgba(255, 255, 255, 0.04);
}

.fm-wb-tab.is-active {
  color: #f8fafc;
  background: rgba(255, 255, 255, 0.07);
  border-color: rgba(148, 163, 184, 0.24);
}

.fm-wb-tab-dot {
  width: 6px;
  height: 6px;
  border-radius: 999px;
  flex-shrink: 0;
}

.fm-wb-controls {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.fm-wb-replay-btn {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  height: 31px;
  padding: 0 13px;
  border-radius: 8px;
  border: 1px solid rgba(16, 185, 129, 0.48);
  background: rgba(16, 185, 129, 0.15);
  color: #6ee7b7;
  font-family: var(--rp-font-family-mono);
  font-size: 0.73rem;
  font-weight: 700;
  cursor: pointer;
  transition: all 0.15s ease;
}

.fm-wb-replay-btn:hover {
  background: rgba(16, 185, 129, 0.25);
  border-color: #34d399;
  color: #ecfdf5;
}

.fm-wb-replay-btn.is-rose {
  border-color: rgba(244, 63, 94, 0.5);
  background: rgba(244, 63, 94, 0.16);
  color: #fda4af;
}

.fm-wb-replay-btn.is-rose:hover {
  background: rgba(244, 63, 94, 0.26);
  border-color: #fb7185;
  color: #fff1f2;
}

.fm-wb-replay-btn.is-amber {
  background: rgba(245, 158, 11, 0.18);
  border-color: rgba(245, 158, 11, 0.5);
  color: #fcd34d;
  box-shadow: none;
}

.fm-wb-replay-btn.is-amber:hover {
  background: rgba(245, 158, 11, 0.28);
}

.fm-wb-tag.is-amber {
  background: rgba(245, 158, 11, 0.14);
  border-color: rgba(245, 158, 11, 0.42);
  color: #fcd34d;
}

.fm-wb-replay-btn.is-violet {
  border-color: rgba(139, 92, 246, 0.5);
  background: rgba(139, 92, 246, 0.16);
  color: #c4b5fd;
}

.fm-wb-replay-btn.is-violet:hover {
  background: rgba(139, 92, 246, 0.26);
  border-color: #a78bfa;
  color: #f5f3ff;
}

.fm-wb-replay-btn.is-cyan {
  border-color: rgba(6, 182, 212, 0.5);
  background: rgba(6, 182, 212, 0.16);
  color: #67e8f9;
}

.fm-wb-replay-btn.is-cyan:hover {
  background: rgba(6, 182, 212, 0.26);
  border-color: #22d3ee;
  color: #ecfeff;
}

.fm-wb-copy-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  height: 31px;
  padding: 0 10px;
  border-radius: 8px;
  border: 1px solid rgba(148, 163, 184, 0.2);
  background: rgba(255, 255, 255, 0.04);
  color: #cbd5e1;
  font-family: var(--rp-font-family-mono);
  font-size: 0.71rem;
  font-weight: 600;
  cursor: pointer;
  transition: all 0.15s ease;
}

.fm-wb-copy-btn:hover {
  border-color: rgba(148, 163, 184, 0.45);
  color: #f8fafc;
}

.fm-wb-copy-btn.is-copied {
  border-color: rgba(16, 185, 129, 0.55);
  color: #34d399;
  background: rgba(16, 185, 129, 0.14);
}

.fm-wb-grid {
  display: grid;
  grid-template-columns: minmax(0, 1.02fr) minmax(0, 0.98fr);
  min-height: 410px;
}

.fm-wb-pane {
  display: flex;
  flex-direction: column;
  min-width: 0;
}

.fm-wb-pane-left {
  border-right: 1px solid rgba(148, 163, 184, 0.12);
  background: #0b0e14;
}

.fm-wb-pane-right {
  background: linear-gradient(180deg, #0d121b 0%, #090d14 100%);
}

.fm-wb-subbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 16px;
  background: rgba(255, 255, 255, 0.02);
  border-bottom: 1px solid rgba(148, 163, 184, 0.09);
  font-family: var(--rp-font-family-mono);
  font-size: 0.72rem;
}

.fm-wb-filename {
  color: #94a3b8;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.fm-wb-tag {
  font-size: 0.66rem;
  font-weight: 700;
  letter-spacing: 0.08em;
  padding: 2px 8px;
  border-radius: 999px;
  background: rgba(16, 185, 129, 0.12);
  color: #34d399;
  border: 1px solid rgba(16, 185, 129, 0.25);
  flex-shrink: 0;
}

.fm-wb-tag.is-cyan {
  background: rgba(6, 182, 212, 0.12);
  color: #22d3ee;
  border-color: rgba(6, 182, 212, 0.28);
}

.fm-wb-tag.is-violet {
  background: rgba(139, 92, 246, 0.14);
  color: #c4b5fd;
  border-color: rgba(139, 92, 246, 0.32);
}

.fm-wb-tag.is-rose {
  background: rgba(244, 63, 94, 0.14);
  color: #fda4af;
  border-color: rgba(244, 63, 94, 0.34);
}

.fm-wb-code-body {
  flex: 1;
  padding: 14px 0;
  overflow-x: auto;
}

.fm-wb-cli-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 16px;
  border-top: 1px solid rgba(148, 163, 184, 0.1);
  background: #080b10;
  font-family: var(--rp-font-family-mono);
  font-size: 0.73rem;
  color: #cbd5e1;
  overflow-x: auto;
  white-space: nowrap;
}

.fm-wb-cli-prompt {
  color: var(--fm-accent, #10b981);
  font-weight: 700;
  user-select: none;
}

/* Right Trace Pane Cards */
.fm-wb-trace {
  flex: 1;
  padding: 16px;
  display: flex;
  flex-direction: column;
  gap: 11px;
  font-family: var(--rp-font-family-mono);
  font-size: 0.75rem;
}

.fm-wb-step {
  border-radius: 10px;
  border: 1px solid rgba(148, 163, 184, 0.14);
  background: rgba(15, 23, 42, 0.55);
  padding: 11px 13px;
  transition: opacity 0.22s ease, transform 0.22s ease, border-color 0.22s ease;
}

.fm-wb-step.is-hidden {
  opacity: 0.16;
  transform: translateY(4px);
}

.fm-wb-step.is-active {
  border-color: rgba(16, 185, 129, 0.48);
  box-shadow: 0 0 0 1px rgba(16, 185, 129, 0.14);
}

.fm-wb-step.is-danger {
  border-color: rgba(244, 63, 94, 0.42);
  background: rgba(244, 63, 94, 0.08);
}

.fm-wb-step-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 7px;
  flex-wrap: wrap;
}

.fm-wb-step-title {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  font-weight: 700;
  color: #f1f5f9;
  font-size: 0.74rem;
}

.fm-wb-method {
  padding: 2px 6px;
  border-radius: 5px;
  font-size: 0.67rem;
  font-weight: 700;
  background: rgba(16, 185, 129, 0.16);
  color: #34d399;
}

.fm-wb-method.is-post {
  background: rgba(6, 182, 212, 0.16);
  color: #22d3ee;
}

.fm-wb-method.is-violet {
  background: rgba(139, 92, 246, 0.18);
  color: #c4b5fd;
}

.fm-wb-method.is-rose {
  background: rgba(244, 63, 94, 0.2);
  color: #fda4af;
}

.fm-wb-metric-pill {
  font-size: 0.68rem;
  font-weight: 600;
  color: #94a3b8;
  background: rgba(255, 255, 255, 0.05);
  padding: 2px 7px;
  border-radius: 5px;
}

.fm-wb-kv-row {
  display: flex;
  flex-wrap: wrap;
  gap: 7px;
  margin-top: 4px;
}

.fm-wb-kv {
  font-size: 0.71rem;
  color: #cbd5e1;
  background: rgba(255, 255, 255, 0.04);
  border: 1px solid rgba(148, 163, 184, 0.12);
  border-radius: 6px;
  padding: 3px 8px;
}

.fm-wb-kv strong {
  color: #34d399;
  font-weight: 600;
}

.fm-wb-kv strong.is-cyan {
  color: #22d3ee;
}

.fm-wb-kv strong.is-violet {
  color: #c4b5fd;
}

.fm-wb-kv strong.is-rose {
  color: #fda4af;
}

.fm-wb-json {
  margin: 0;
  padding: 8px 10px;
  border-radius: 7px;
  background: #070a0f;
  border: 1px solid rgba(148, 163, 184, 0.1);
  color: #cbd5e1;
  font-size: 0.72rem;
  line-height: 1.55;
  overflow-x: auto;
  white-space: pre;
}

.fm-wb-progress-track {
  height: 6px;
  border-radius: 999px;
  background: rgba(148, 163, 184, 0.16);
  overflow: hidden;
  margin: 6px 0 4px;
}

.fm-wb-progress-fill {
  height: 100%;
  border-radius: 999px;
  background: linear-gradient(90deg, var(--fm-cyan, #06b6d4), var(--fm-accent, #10b981));
  transition: width 0.32s ease;
}

.fm-wb-sse-stream {
  padding: 9px 11px;
  border-radius: 8px;
  background: #070a0f;
  border: 1px solid rgba(139, 92, 246, 0.25);
  color: #e2e8f0;
  font-size: 0.78rem;
  line-height: 1.55;
  min-height: 46px;
}

.fm-wb-cursor {
  display: inline-block;
  width: 7px;
  height: 14px;
  margin-left: 2px;
  vertical-align: -2px;
  background: #a78bfa;
  animation: fm-wb-blink 0.8s steps(2, start) infinite;
}

.fm-wb-sse-frames {
  display: flex;
  flex-direction: column;
  gap: 3px;
  margin-top: 6px;
  font-size: 0.69rem;
  color: #94a3b8;
}

.fm-wb-sse-frame {
  display: flex;
  align-items: center;
  gap: 8px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.fm-wb-sse-ev {
  color: #a78bfa;
  font-weight: 600;
  flex-shrink: 0;
}

.fm-wb-bfs-list {
  display: flex;
  flex-direction: column;
  gap: 5px;
  margin-top: 6px;
}

.fm-wb-bfs-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 5px 8px;
  border-radius: 6px;
  background: rgba(7, 10, 15, 0.72);
  border: 1px solid rgba(148, 163, 184, 0.1);
  font-size: 0.71rem;
  flex-wrap: wrap;
}

.fm-wb-bfs-row.is-bad {
  border-color: rgba(244, 63, 94, 0.45);
  background: rgba(244, 63, 94, 0.12);
}

.fm-wb-repro-bar {
  margin-top: 8px;
  padding: 7px 9px;
  border-radius: 7px;
  background: #070a0f;
  border: 1px solid rgba(148, 163, 184, 0.14);
  font-size: 0.69rem;
  color: #94a3b8;
  overflow-x: auto;
  white-space: nowrap;
}

.fm-wb-repro-bar span {
  color: #fda4af;
  font-weight: 600;
}

@keyframes fm-wb-pulse {
  0% { box-shadow: 0 0 0 0 rgba(16, 185, 129, 0.55); }
  70% { box-shadow: 0 0 0 8px rgba(16, 185, 129, 0); }
  100% { box-shadow: 0 0 0 0 rgba(16, 185, 129, 0); }
}

@keyframes fm-wb-blink {
  to { visibility: hidden; }
}

@media (max-width: 960px) {
  .fm-wb-grid {
    grid-template-columns: minmax(0, 1fr);
  }
  .fm-wb-pane-left {
    border-right: none;
    border-bottom: 1px solid rgba(148, 163, 184, 0.12);
  }
}

@media (max-width: 680px) {
  .fm-hero-centered {
    padding: 52px 0 44px;
  }
  .fm-install-bar {
    flex-wrap: wrap;
    padding: 8px;
  }
  .fm-install-seg {
    width: 100%;
    justify-content: space-between;
  }
  .fm-install-seg-btn {
    flex: 1;
    text-align: center;
  }
}
`;

export function HeroSection() {
  const [installId, setInstallId] = useState(INSTALL_METHODS[0].id);
  const [installCopied, setInstallCopied] = useState(false);

  const [scenarioId, setScenarioId] = useState<ScenarioId>('http-openapi');
  const [specCopied, setSpecCopied] = useState(false);

  // Interactive replay state — starts COMPLETED on load/SSR so zero empty states!
  const [isReplaying, setIsReplaying] = useState(false);
  const [traceStage, setTraceStage] = useState(3);
  const [casRemaining, setCasRemaining] = useState(2);
  const [mcpProgress, setMcpProgress] = useState(100);
  const [aiTokenCount, setAiTokenCount] = useState(AI_STREAM_TOKENS.length);
  const [aiToolChunkCount, setAiToolChunkCount] = useState(
    AI_TOOL_DELTA_CHUNKS.length,
  );
  const [aiStreamDone, setAiStreamDone] = useState(true);

  const timersRef = useRef<number[]>([]);

  const clearTimers = useCallback(() => {
    for (const id of timersRef.current) {
      window.clearTimeout(id);
    }
    timersRef.current = [];
  }, []);

  useEffect(() => {
    return () => clearTimers();
  }, [clearTimers]);

  const activeInstall =
    INSTALL_METHODS.find((m) => m.id === installId) ?? INSTALL_METHODS[0];
  const activeScenario =
    WIRE_WORKBENCH_SCENARIOS.find((s) => s.id === scenarioId) ??
    WIRE_WORKBENCH_SCENARIOS[0];

  const snapCompletedState = (nextId: ScenarioId) => {
    clearTimers();
    setIsReplaying(false);
    setTraceStage(3);
    if (nextId === 'http-openapi') {
      setCasRemaining(2);
    } else if (nextId === 'mcp') {
      setMcpProgress(100);
    } else if (nextId === 'ai-sse') {
      setAiTokenCount(AI_STREAM_TOKENS.length);
      setAiToolChunkCount(AI_TOOL_DELTA_CHUNKS.length);
      setAiStreamDone(true);
    }
  };

  const handleSelectScenario = (nextId: ScenarioId) => {
    setScenarioId(nextId);
    setSpecCopied(false);
    snapCompletedState(nextId);
  };

  const handleReplay = () => {
    clearTimers();
    setIsReplaying(true);

    const schedule = (fn: () => void, ms: number) => {
      const id = window.setTimeout(fn, ms);
      timersRef.current.push(id);
    };

    if (scenarioId === 'http-openapi') {
      setTraceStage(1);
      setCasRemaining(3);
      schedule(() => {
        setTraceStage(2);
        setCasRemaining(2);
      }, 360);
      schedule(() => {
        setTraceStage(3);
        setIsReplaying(false);
      }, 820);
      return;
    }

    if (scenarioId === 'mcp') {
      setTraceStage(1);
      setMcpProgress(0);
      schedule(() => {
        setTraceStage(2);
        setMcpProgress(50);
      }, 320);
      schedule(() => {
        setMcpProgress(100);
      }, 780);
      schedule(() => {
        setTraceStage(3);
        setIsReplaying(false);
      }, 1180);
      return;
    }

    if (scenarioId === 'ai-sse') {
      setTraceStage(1);
      setAiTokenCount(0);
      setAiToolChunkCount(0);
      setAiStreamDone(false);

      schedule(() => {
        setTraceStage(2);
      }, 220);

      AI_STREAM_TOKENS.forEach((_, idx) => {
        schedule(
          () => {
            setAiTokenCount(idx + 1);
          },
          340 + idx * 135,
        );
      });

      const afterText = 340 + AI_STREAM_TOKENS.length * 135 + 140;
      AI_TOOL_DELTA_CHUNKS.forEach((_, idx) => {
        schedule(
          () => {
            setAiToolChunkCount(idx + 1);
          },
          afterText + idx * 180,
        );
      });

      schedule(
        () => {
          setTraceStage(3);
          setAiStreamDone(true);
          setIsReplaying(false);
        },
        afterText + AI_TOOL_DELTA_CHUNKS.length * 180 + 180,
      );
      return;
    }

    // The two that print a report
    setTraceStage(1);
    schedule(() => setTraceStage(2), 380);
    schedule(() => {
      setTraceStage(3);
      setIsReplaying(false);
    }, 840);
  };

  const handleCopyInstall = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard.writeText(activeInstall.command);
      setInstallCopied(true);
      window.setTimeout(() => setInstallCopied(false), 1800);
    }
  };

  const handleCopySpec = () => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      void navigator.clipboard.writeText(activeScenario.code);
      setSpecCopied(true);
      window.setTimeout(() => setSpecCopied(false), 1800);
    }
  };

  const getHighlightedLines = (): number[] | undefined => {
    if (!isReplaying) return undefined;
    if (scenarioId === 'http-openapi') {
      if (traceStage === 1) return [15, 16, 17, 18];
      if (traceStage === 2) return [14, 19];
      return [20, 21, 22, 23, 24, 25, 26, 27];
    }
    if (scenarioId === 'mcp') {
      if (traceStage === 1) return [5, 6, 7, 8, 9];
      if (traceStage === 2) return [12, 13, 14, 15, 16];
      return [20, 21, 22, 23];
    }
    if (scenarioId === 'ai-sse') {
      if (traceStage === 1) return [5, 6, 7, 8, 9];
      return [12, 13, 14, 15, 16, 17, 18, 19, 20];
    }
    if (scenarioId === 'real-server') {
      if (traceStage === 1) return [15];
      if (traceStage === 2) return [9, 10, 11, 19];
      return [4, 5, 6];
    }
    if (traceStage === 2) return [19, 20, 21, 22];
    if (traceStage === 3) return [8, 11, 12, 13];
    return [1, 2, 3, 4, 5, 6, 7];
  };

  const streamedText = AI_STREAM_TOKENS.slice(0, aiTokenCount).join('');
  const streamedToolJson = AI_TOOL_DELTA_CHUNKS.slice(0, aiToolChunkCount).join(
    '',
  );

  return (
    <section
      className="fm-hero fm-hero-centered fm-hero-split"
      aria-label="Introduction"
    >
      <style>{WORKBENCH_STYLES}</style>

      <div className="fm-hero-centered-backdrop" aria-hidden="true">
        <div className="fm-hero-aurora" />
        <div className="fm-hero-signal-grid" />
      </div>

      <div className="fm-container">
        <div className="fm-hero-stage">
          <div className="fm-hero-editorial">
            <Link href="/guide/whats-new" className="fm-live-pill">
              <span className="fm-live-dot" aria-hidden="true" />
              <span>
                New in 0.15: learns an API from its traffic, makes any file
              </span>
              <span aria-hidden="true">→</span>
            </Link>

            <h1 className="fm-hero-display">
              <span className="fm-hero-display-line">
                Intercept every protocol.
              </span>
              <span className="fm-hero-gradient">
                Prove the rules it follows.
              </span>
            </h1>

            <p className="fm-hero-subtitle">
              Write down how an API behaves, once. <code>ferrimock</code> serves
              it as a mock for HTTP, GraphQL, MCP and LLM streams, proves that
              the design holds, and tests the real server against the same file.
            </p>

            <div className="fm-hero-cta-row">
              <Link href="/guide/quickstart" className="fm-cta-primary">
                Get Started
                <span aria-hidden="true">→</span>
              </Link>
              <Link href="/playground" className="fm-cta-secondary">
                Try it in this page
              </Link>
              <Link href="/verify/overview" className="fm-cta-secondary">
                See what it proves
              </Link>
            </div>

            {/* Inline Segmented Install Command Bar */}
            <div className="fm-install-strip">
              <div className="fm-install-bar">
                <div
                  className="fm-install-seg"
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
                        className={`fm-install-seg-btn${isActive ? ' is-active' : ''}`}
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

                <div className="fm-install-code-wrap">
                  <span className="fm-install-dollar" aria-hidden="true">
                    $
                  </span>
                  <code className="fm-install-text">
                    {activeInstall.command}
                  </code>
                </div>

                <button
                  type="button"
                  className={`fm-install-copy${installCopied ? ' is-copied' : ''}`}
                  onClick={handleCopyInstall}
                  aria-label="Copy install command"
                >
                  {installCopied ? 'Copied ✓' : 'Copy'}
                </button>
              </div>
              <p className="fm-install-caption">{activeInstall.note}</p>
            </div>
          </div>
          <OrderFan />
        </div>

        {/* Full-Width Interactive Live Wire Intercept & Proof Workbench */}
        <section className="fm-wb" aria-label="Examples you can replay">
          <div className="fm-wb-topbar">
            <div className="fm-wb-left-chrome">
              <div className="fm-wb-brand">
                <span className="fm-wb-signal" aria-hidden="true" />
                <span>LIVE</span>
              </div>

              <div
                className="fm-wb-tabs"
                role="tablist"
                aria-label="Live wire scenarios"
              >
                {WIRE_WORKBENCH_SCENARIOS.map((item) => {
                  const isActive = item.id === activeScenario.id;
                  return (
                    <button
                      key={item.id}
                      type="button"
                      role="tab"
                      aria-selected={isActive}
                      className={`fm-wb-tab${isActive ? ' is-active' : ''}`}
                      onClick={() => handleSelectScenario(item.id)}
                    >
                      <span
                        className="fm-wb-tab-dot"
                        style={{ background: ACCENT_HEX[item.accentToken] }}
                        aria-hidden="true"
                      />
                      <span>{item.tabLabel}</span>
                    </button>
                  );
                })}
              </div>
            </div>

            <div className="fm-wb-controls">
              <button
                type="button"
                className={`fm-wb-replay-btn${
                  activeScenario.accentToken !== 'emerald'
                    ? ` is-${activeScenario.accentToken}`
                    : ''
                }`}
                onClick={handleReplay}
              >
                {isReplaying
                  ? activeScenario.runningLabel
                  : activeScenario.actionLabel}
              </button>
              <button
                type="button"
                className={`fm-wb-copy-btn${specCopied ? ' is-copied' : ''}`}
                onClick={handleCopySpec}
                aria-label="Copy declarative mock spec"
              >
                {specCopied ? 'Copied ✓' : 'Copy'}
              </button>
            </div>
          </div>

          <div className="fm-wb-grid">
            {/* Left Pane: Declarative YAML Spec */}
            <div className="fm-wb-pane fm-wb-pane-left">
              <div className="fm-wb-subbar">
                <span className="fm-wb-filename">
                  {activeScenario.filename}
                </span>
                <span
                  className={`fm-wb-tag${
                    activeScenario.accentToken !== 'emerald'
                      ? ` is-${activeScenario.accentToken}`
                      : ''
                  }`}
                >
                  {activeScenario.protocolTag}
                </span>
              </div>

              <div className="fm-wb-code-body">
                <CodeView
                  code={activeScenario.code}
                  language={activeScenario.language}
                  highlightLines={getHighlightedLines()}
                />
              </div>

              <div className="fm-wb-cli-bar">
                <span className="fm-wb-cli-prompt" aria-hidden="true">
                  $
                </span>
                <span>{activeScenario.cliCommand}</span>
              </div>
            </div>

            {/* Right Pane: Live Wire Trace / SSE Stream / Proof Output */}
            <div className="fm-wb-pane fm-wb-pane-right">
              <div className="fm-wb-subbar">
                <span className="fm-wb-filename">
                  {scenarioId === 'real-server'
                    ? 'requests to localhost:8080'
                    : scenarioId === 'verify-check'
                      ? 'ferrimock-verify · report'
                      : 'wire intercept · live trace'}
                </span>
                <span
                  className={`fm-wb-tag${
                    activeScenario.accentToken !== 'emerald'
                      ? ` is-${activeScenario.accentToken}`
                      : ''
                  }`}
                >
                  {isReplaying ? 'LIVE…' : activeScenario.statusBadge}
                </span>
              </div>

              <div className="fm-wb-trace" aria-live="polite">
                {scenarioId === 'http-openapi' && (
                  <>
                    <div
                      className={`fm-wb-step${traceStage >= 1 ? (traceStage === 1 && isReplaying ? ' is-active' : '') : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method">GET</span>
                          <span>/api/orders/ord_42</span>
                        </span>
                        <span className="fm-wb-metric-pill">request</span>
                      </div>
                      <div className="fm-wb-kv-row">
                        <span className="fm-wb-kv">
                          header <strong>x-tier: vip</strong>
                        </span>
                        <span className="fm-wb-kv">
                          world <strong>seed=42</strong>
                        </span>
                      </div>
                    </div>

                    <div
                      className={`fm-wb-step${traceStage >= 2 ? (traceStage === 2 && isReplaying ? ' is-active' : '') : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span>Matched in 153.9 ns</span>
                        </span>
                        <span className="fm-wb-metric-pill">
                          priority 100 wins
                        </span>
                      </div>
                      <div className="fm-wb-kv-row">
                        <span className="fm-wb-kv">
                          mock <strong>get-order-vip</strong>
                        </span>
                        <span className="fm-wb-kv">
                          times:{' '}
                          <strong>
                            {casRemaining === 3 ? '3 left' : '2 left'}
                          </strong>
                        </span>
                        <span className="fm-wb-kv">
                          captures.id=<strong>&quot;ord_42&quot;</strong>
                        </span>
                      </div>
                    </div>

                    <div
                      className={`fm-wb-step${traceStage >= 3 ? (isReplaying ? ' is-active' : '') : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method">200 OK</span>
                          <span>application/json</span>
                        </span>
                        <span className="fm-wb-metric-pill">your template</span>
                      </div>
                      <pre className="fm-wb-json">{`{
  "id": "ord_42",
  "customer": "Ada Lovelace",
  "status": "priority_shipped"
}`}</pre>
                    </div>

                    <div
                      className={`fm-wb-step${traceStage >= 3 ? '' : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method">POST</span>
                          <span>/api/orders, then GET</span>
                        </span>
                        <span className="fm-wb-metric-pill">
                          the rest of the API remembers
                        </span>
                      </div>
                      <pre className="fm-wb-json">{`201 { "id": "01MAGBDXNR…", "status": "draft", "total": 40 }
200 { "id": "01MAGBDXNR…", "status": "draft", "total": 40 }`}</pre>
                    </div>
                  </>
                )}

                {scenarioId === 'mcp' && (
                  <>
                    <div
                      className={`fm-wb-step${traceStage >= 1 ? (traceStage === 1 && isReplaying ? ' is-active' : '') : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method is-post">POST</span>
                          <span>/mcp · tools/call</span>
                        </span>
                        <span className="fm-wb-metric-pill">
                          Mcp-Method: tools/call
                        </span>
                      </div>
                      <div className="fm-wb-kv-row">
                        <span className="fm-wb-kv">
                          tool{' '}
                          <strong className="is-cyan">deploy_service</strong>
                        </span>
                        <span className="fm-wb-kv">
                          arguments{' '}
                          <strong className="is-cyan">
                            {'{ env: "staging" }'}
                          </strong>
                        </span>
                      </div>
                    </div>

                    <div
                      className={`fm-wb-step${traceStage >= 2 ? (traceStage === 2 && isReplaying ? ' is-active' : '') : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span>event: message · notifications/progress</span>
                        </span>
                        <span className="fm-wb-metric-pill">
                          {mcpProgress}% ·{' '}
                          {mcpProgress < 100
                            ? 'pushing image'
                            : 'rollout healthy'}
                        </span>
                      </div>
                      <div className="fm-wb-progress-track">
                        <div
                          className="fm-wb-progress-fill"
                          style={{ width: `${mcpProgress}%` }}
                        />
                      </div>
                      <div className="fm-wb-kv-row">
                        <span className="fm-wb-kv">
                          frame 1:{' '}
                          <strong className="is-cyan">50% pushing image</strong>
                        </span>
                        <span className="fm-wb-kv">
                          frame 2:{' '}
                          <strong className="is-cyan">
                            100% rollout healthy
                          </strong>
                        </span>
                      </div>
                    </div>

                    <div
                      className={`fm-wb-step${traceStage >= 3 ? (isReplaying ? ' is-active' : '') : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method is-post">
                            JSON-RPC 2.0
                          </span>
                          <span>structuredContent</span>
                        </span>
                        <span className="fm-wb-metric-pill">
                          no session needed
                        </span>
                      </div>
                      <pre className="fm-wb-json">{`{
  "jsonrpc": "2.0", "id": 4,
  "result": {
    "resultType": "complete",
    "structuredContent": {
      "release": "v2.14.0", "env": "staging", "healthy": true
    }
  }
}`}</pre>
                    </div>
                  </>
                )}

                {scenarioId === 'ai-sse' && (
                  <>
                    <div
                      className={`fm-wb-step${traceStage >= 1 ? '' : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method is-violet">POST</span>
                          <span>/v1/messages · claude-sonnet-4</span>
                        </span>
                        <span className="fm-wb-metric-pill">
                          same timing with seed 42
                        </span>
                      </div>
                      <div className="fm-wb-kv-row">
                        <span className="fm-wb-kv">
                          ttft <strong className="is-violet">30ms</strong>
                        </span>
                        <span className="fm-wb-kv">
                          cadence{' '}
                          <strong className="is-violet">120 tok/s</strong>
                        </span>
                        <span className="fm-wb-kv">
                          stream{' '}
                          <strong className="is-violet">auto (SSE)</strong>
                        </span>
                      </div>
                    </div>

                    <div
                      className={`fm-wb-step${traceStage >= 2 ? (isReplaying ? ' is-active' : '') : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span>Stream, as Anthropic sends it</span>
                        </span>
                        <span className="fm-wb-metric-pill">
                          {aiTokenCount}/{AI_STREAM_TOKENS.length} text chunks
                        </span>
                      </div>
                      <div className="fm-wb-sse-stream">
                        <span>{streamedText}</span>
                        {!aiStreamDone && (
                          <span className="fm-wb-cursor" aria-hidden="true" />
                        )}
                      </div>
                      <div className="fm-wb-sse-frames">
                        <div className="fm-wb-sse-frame">
                          <span className="fm-wb-sse-ev">message_start</span>
                          <span>msg_01F9 · model=claude-sonnet-4</span>
                        </div>
                        {aiTokenCount > 0 && (
                          <div className="fm-wb-sse-frame">
                            <span className="fm-wb-sse-ev">
                              content_block_delta
                            </span>
                            <span>
                              text_delta: &quot;
                              {AI_STREAM_TOKENS[Math.max(0, aiTokenCount - 1)]}
                              &quot;
                            </span>
                          </div>
                        )}
                        {aiToolChunkCount > 0 && (
                          <div className="fm-wb-sse-frame">
                            <span className="fm-wb-sse-ev">tool_use</span>
                            <span>deploy_service({streamedToolJson})</span>
                          </div>
                        )}
                        {aiStreamDone && (
                          <div className="fm-wb-sse-frame">
                            <span className="fm-wb-sse-ev">message_stop</span>
                            <span>stop_reason=&quot;tool_use&quot; · done</span>
                          </div>
                        )}
                      </div>
                    </div>
                  </>
                )}

                {scenarioId === 'verify-check' && (
                  <>
                    <div
                      className={`fm-wb-step${traceStage >= 1 ? '' : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method">✓ 5 PROVED</span>
                          <span>for every request and every path</span>
                        </span>
                        <span className="fm-wb-metric-pill">48 ms</span>
                      </div>
                    </div>

                    <div
                      className={`fm-wb-step is-danger${traceStage >= 2 ? '' : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method is-rose">✗ V002</span>
                          <span>export-orders can never answer</span>
                        </span>
                      </div>
                      <div className="fm-wb-kv-row">
                        <span className="fm-wb-kv">
                          <strong className="is-rose">
                            GET /api/orders/export
                          </strong>
                        </span>
                        <span className="fm-wb-kv">
                          goes to <strong>get-order</strong>,
                          id=&quot;export&quot;
                        </span>
                      </div>
                    </div>

                    <div
                      className={`fm-wb-step is-danger${traceStage >= 3 ? '' : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method is-rose">✗ V034</span>
                          <span>shipped-never-cancelled, in 3 steps</span>
                        </span>
                      </div>
                      <div className="fm-wb-bfs-list">
                        <div className="fm-wb-bfs-row">
                          <span>1. pay</span>
                          <span>draft → paid</span>
                        </div>
                        <div className="fm-wb-bfs-row">
                          <span>2. ship</span>
                          <span>paid → shipped</span>
                        </div>
                        <div className="fm-wb-bfs-row is-bad">
                          <span>3. cancel</span>
                          <span>shipped → cancelled ✗</span>
                        </div>
                      </div>
                    </div>
                  </>
                )}

                {scenarioId === 'real-server' && (
                  <>
                    <div
                      className={`fm-wb-step${traceStage >= 1 ? '' : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method">POST</span>
                          <span>/orders</span>
                        </span>
                        <span className="fm-wb-metric-pill">201 · draft</span>
                      </div>
                    </div>

                    <div
                      className={`fm-wb-step is-danger${traceStage >= 2 ? '' : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method is-rose">POST</span>
                          <span>/orders/1/ship</span>
                        </span>
                        <span className="fm-wb-metric-pill">
                          200, expected refused
                        </span>
                      </div>
                      <div className="fm-wb-kv-row">
                        <span className="fm-wb-kv">
                          <strong className="is-rose">✗ V100</strong> breaks
                          pay-before-ship
                        </span>
                        <span className="fm-wb-kv">
                          The server shipped an order nobody paid for.
                        </span>
                      </div>
                    </div>

                    <div
                      className={`fm-wb-step${traceStage >= 3 ? '' : ' is-hidden'}`}
                    >
                      <div className="fm-wb-step-head">
                        <span className="fm-wb-step-title">
                          <span className="fm-wb-method">✓ V105</span>
                          <span>after the fix</span>
                        </span>
                        <span className="fm-wb-metric-pill">261 ms</span>
                      </div>
                      <div className="fm-wb-kv-row">
                        <span className="fm-wb-kv">
                          <strong>21 of 21</strong> tests of a complete suite
                        </span>
                        <span className="fm-wb-kv">
                          <strong>1,592</strong> requests
                        </span>
                        <span className="fm-wb-kv">
                          <strong>92</strong> orders
                        </span>
                      </div>
                    </div>
                  </>
                )}
              </div>
            </div>
          </div>
        </section>
      </div>
    </section>
  );
}
