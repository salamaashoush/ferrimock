import mermaid, { type MermaidConfig } from 'mermaid';
import { useEffect, useId, useRef, useState } from 'react';

interface FerrimockMermaidProps {
  code: string;
}

function getThemeCss(isDark: boolean): string {
  const base = `
    .node rect, .node polygon, .node path, .node .label-container { rx: 10px; ry: 10px; stroke-width: 1.5px; filter: none; }
    .cluster rect { rx: 12px; ry: 12px; stroke-dasharray: 5 4; stroke-width: 1.25px; filter: none; }
    .cluster-label span, .cluster-label p {
      font-family: "JetBrains Mono", ui-monospace, SFMono-Regular, monospace;
      font-size: 11px;
      font-weight: 600;
      letter-spacing: 0.07em;
      text-transform: uppercase;
    }
    .nodeLabel, .cluster-label { line-height: 1.4; font-size: 13px; font-weight: 500; }
    .nodeLabel p, .edgeLabel p, .cluster-label p { margin: 0; padding: 0; line-height: 1.4; }
    .edgeLabel {
      font-family: "JetBrains Mono", ui-monospace, SFMono-Regular, monospace;
      font-size: 11px;
      padding: 2px 6px;
      border-radius: 5px;
    }
    rect.actor { rx: 8px; ry: 8px; }
    rect.note { rx: 8px; ry: 8px; stroke-width: 1.25px; }
  `;

  if (isDark) {
    return `${base}
      .cluster rect { fill: rgba(16, 185, 129, 0.05); stroke: rgba(16, 185, 129, 0.3); }
      .cluster-label span, .cluster-label p { color: #34d399; }
      .node.fmEmerald .label-container, .node.fmEmerald rect, .node.fmEmerald polygon, .node.fmEmerald path { fill: #06211a; stroke: #10b981; }
      .node.fmEmerald .nodeLabel, .node.fmEmerald .nodeLabel p { color: #d1fae5; }
      .node.fmCyan .label-container, .node.fmCyan rect, .node.fmCyan polygon, .node.fmCyan path { fill: #071d29; stroke: #22d3ee; }
      .node.fmCyan .nodeLabel, .node.fmCyan .nodeLabel p { color: #cffafe; }
      .node.fmViolet .label-container, .node.fmViolet rect, .node.fmViolet polygon, .node.fmViolet path { fill: #17122b; stroke: #a78bfa; }
      .node.fmViolet .nodeLabel, .node.fmViolet .nodeLabel p { color: #ede9fe; }
      .node.fmRose .label-container, .node.fmRose rect, .node.fmRose polygon, .node.fmRose path { fill: #240c16; stroke: #fb7185; }
      .node.fmRose .nodeLabel, .node.fmRose .nodeLabel p { color: #ffe4e6; }
      .node.fmSlate .label-container, .node.fmSlate rect, .node.fmSlate polygon, .node.fmSlate path { fill: #0b1018; stroke: rgba(148, 163, 184, 0.32); }
      .node.fmSlate .nodeLabel, .node.fmSlate .nodeLabel p { color: #f1f5f9; }
      .flowchart-link { stroke: #64748b; }
      .arrowheadPath, marker path { fill: #10b981; stroke: #10b981; }
      .edgeLabel { color: #cbd5e1; background-color: #05080d; }
      .messageText { fill: #f1f5f9; }
      .loopLine { stroke: rgba(34, 211, 238, 0.38); }
      .labelBox { fill: #071d29; stroke: rgba(34, 211, 238, 0.45); }
      .labelText, .loopText { fill: #cffafe; }
      rect.note { fill: rgba(167, 139, 250, 0.12); stroke: rgba(167, 139, 250, 0.45); }
      text.noteText, text.noteText tspan { fill: #ede9fe; }
    `;
  }

  return `${base}
    .cluster rect { fill: #eef3f7; stroke: rgba(5, 150, 105, 0.3); }
    .cluster-label span, .cluster-label p { color: #047857; }
    .node.fmEmerald .label-container, .node.fmEmerald rect, .node.fmEmerald polygon, .node.fmEmerald path { fill: #ecfdf5; stroke: #059669; }
    .node.fmEmerald .nodeLabel, .node.fmEmerald .nodeLabel p { color: #064e3b; }
    .node.fmCyan .label-container, .node.fmCyan rect, .node.fmCyan polygon, .node.fmCyan path { fill: #f0f9ff; stroke: #0284c7; }
    .node.fmCyan .nodeLabel, .node.fmCyan .nodeLabel p { color: #0c4a6e; }
    .node.fmViolet .label-container, .node.fmViolet rect, .node.fmViolet polygon, .node.fmViolet path { fill: #f5f3ff; stroke: #7c3aed; }
    .node.fmViolet .nodeLabel, .node.fmViolet .nodeLabel p { color: #4c1d95; }
    .node.fmRose .label-container, .node.fmRose rect, .node.fmRose polygon, .node.fmRose path { fill: #fff1f2; stroke: #e11d48; }
    .node.fmRose .nodeLabel, .node.fmRose .nodeLabel p { color: #881337; }
    .node.fmSlate .label-container, .node.fmSlate rect, .node.fmSlate polygon, .node.fmSlate path { fill: #ffffff; stroke: #cbd5e1; }
    .node.fmSlate .nodeLabel, .node.fmSlate .nodeLabel p { color: #0b1320; }
    .flowchart-link { stroke: #64748b; }
    .arrowheadPath, marker path { fill: #059669; stroke: #059669; }
    rect.note { fill: #f5f3ff; stroke: rgba(124, 58, 237, 0.35); }
    text.noteText, text.noteText tspan { fill: #4c1d95; }
  `;
}

function getMermaidConfig(isDark: boolean): MermaidConfig {
  const fontFamily =
    '"IBM Plex Sans", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif';
  const shared = {
    securityLevel: 'loose' as const,
    startOnLoad: false,
    theme: 'base' as const,
    look: 'neo' as const,
    fontFamily,
    themeCSS: getThemeCss(isDark),
    flowchart: {
      curve: 'basis' as const,
      nodeSpacing: 34,
      rankSpacing: 44,
      padding: 20,
      wrappingWidth: 260,
      htmlLabels: true,
    },
    sequence: {
      mirrorActors: false,
      actorMargin: 32,
      width: 150,
      height: 46,
      messageMargin: 34,
      boxMargin: 10,
      noteMargin: 12,
      diagramMarginX: 16,
      diagramMarginY: 16,
      useMaxWidth: true,
    },
  };

  if (isDark) {
    return {
      ...shared,
      themeVariables: {
        darkMode: true,
        background: 'transparent',
        fontFamily,
        fontSize: '13px',
        primaryColor: '#06211a',
        primaryTextColor: '#f1f5f9',
        primaryBorderColor: '#10b981',
        secondaryColor: '#071d29',
        secondaryTextColor: '#cffafe',
        secondaryBorderColor: '#22d3ee',
        tertiaryColor: '#17122b',
        tertiaryTextColor: '#ede9fe',
        tertiaryBorderColor: '#a78bfa',
        lineColor: '#64748b',
        textColor: '#f1f5f9',
        mainBkg: '#0b1018',
        nodeBorder: '#10b981',
        clusterBkg: 'rgba(16, 185, 129, 0.05)',
        clusterBorder: 'rgba(16, 185, 129, 0.32)',
        defaultLinkColor: '#64748b',
        titleColor: '#f1f5f9',
        edgeLabelBackground: '#05080d',
        actorBkg: '#101824',
        actorBorder: '#10b981',
        actorTextColor: '#f1f5f9',
        actorLineColor: 'rgba(16, 185, 129, 0.35)',
        signalColor: '#94a3b8',
        signalTextColor: '#f1f5f9',
        labelBoxBkgColor: '#071d29',
        labelBoxBorderColor: 'rgba(34, 211, 238, 0.45)',
        labelTextColor: '#cffafe',
        loopTextColor: '#cffafe',
        noteBkgColor: 'rgba(167, 139, 250, 0.12)',
        noteBorderColor: 'rgba(167, 139, 250, 0.45)',
        noteTextColor: '#ede9fe',
        sequenceNumberColor: '#05080d',
      },
    };
  }

  return {
    ...shared,
    themeVariables: {
      darkMode: false,
      background: 'transparent',
      fontFamily,
      fontSize: '13px',
      primaryColor: '#ecfdf5',
      primaryTextColor: '#064e3b',
      primaryBorderColor: '#059669',
      secondaryColor: '#f0f9ff',
      secondaryTextColor: '#0c4a6e',
      secondaryBorderColor: '#0284c7',
      tertiaryColor: '#f5f3ff',
      tertiaryTextColor: '#4c1d95',
      tertiaryBorderColor: '#7c3aed',
      lineColor: '#64748b',
      textColor: '#0b1320',
      mainBkg: '#ffffff',
      nodeBorder: '#059669',
      clusterBkg: '#eef3f7',
      clusterBorder: 'rgba(5, 150, 105, 0.3)',
      defaultLinkColor: '#64748b',
      titleColor: '#0b1320',
      edgeLabelBackground: '#f6f9fb',
      actorBkg: '#ffffff',
      actorBorder: '#059669',
      actorTextColor: '#0b1320',
      actorLineColor: 'rgba(15, 23, 42, 0.2)',
      signalColor: '#475569',
      signalTextColor: '#0b1320',
      labelBoxBkgColor: '#f0f9ff',
      labelBoxBorderColor: 'rgba(2, 132, 199, 0.38)',
      labelTextColor: '#0c4a6e',
      loopTextColor: '#0c4a6e',
      noteBkgColor: '#f5f3ff',
      noteBorderColor: 'rgba(124, 58, 237, 0.35)',
      noteTextColor: '#4c1d95',
      sequenceNumberColor: '#ffffff',
    },
  };
}

export default function FerrimockMermaid({ code }: FerrimockMermaidProps) {
  const id = `fm-diag-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`;
  const [svg, setSvg] = useState('');
  const [zoom, setZoom] = useState(1);
  const [renderError, setRenderError] = useState(false);
  const lastKey = useRef<string | null>(null);

  useEffect(() => {
    let cancelled = false;

    const render = async () => {
      const rootClass = document.documentElement.classList;
      const isDark =
        rootClass.contains('dark') || rootClass.contains('rp-dark');
      const key = `${isDark ? 'dark' : 'light'}:${code}`;
      if (lastKey.current === key) return;
      lastKey.current = key;

      try {
        mermaid.initialize(getMermaidConfig(isDark));
        const { svg: rendered } = await mermaid.render(
          `${id}-${isDark ? 'd' : 'l'}`,
          code,
        );
        const shadowCss = isDark
          ? 'filter:drop-shadow(0 4px 12px rgba(0,0,0,0.5));'
          : 'filter:drop-shadow(0 2px 6px rgba(11,19,32,0.07));';
        const cleaned = rendered.replace(
          /filter:\s*drop-shadow\([^;]*\);?/g,
          shadowCss,
        );
        if (!cancelled) {
          setSvg(cleaned);
          setRenderError(false);
        }
      } catch {
        lastKey.current = null;
        if (!cancelled) setRenderError(true);
      }
    };

    void render();
    const observer = new MutationObserver(() => {
      void render();
    });
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['class'],
    });

    return () => {
      cancelled = true;
      observer.disconnect();
    };
  }, [code, id]);

  if (renderError) return null;

  const zoomOut = () => setZoom((z) => Math.max(0.7, +(z - 0.15).toFixed(2)));
  const zoomIn = () => setZoom((z) => Math.min(1.6, +(z + 0.15).toFixed(2)));
  const zoomReset = () => setZoom(1);

  return (
    <div className="fm-diagram-card">
      <div className="fm-diagram-toolbar">
        <span className="fm-diagram-badge">SIGNAL DIAGRAM</span>
        <fieldset className="fm-diagram-controls" aria-label="Diagram zoom">
          <button
            type="button"
            className="fm-diagram-btn"
            onClick={zoomOut}
            aria-label="Zoom out diagram"
          >
            −
          </button>
          <button
            type="button"
            className="fm-diagram-btn fm-diagram-btn-pct"
            onClick={zoomReset}
            aria-label="Reset diagram zoom"
          >
            {Math.round(zoom * 100)}%
          </button>
          <button
            type="button"
            className="fm-diagram-btn"
            onClick={zoomIn}
            aria-label="Zoom in diagram"
          >
            +
          </button>
        </fieldset>
      </div>
      <div className="fm-diagram-canvas">
        <div
          className="fm-diagram-svg"
          style={
            zoom !== 1
              ? { transform: `scale(${zoom})`, transformOrigin: 'top center' }
              : undefined
          }
          // biome-ignore lint/security/noDangerouslySetInnerHtml: Mermaid renders sanitized SVG
          dangerouslySetInnerHTML={{ __html: svg }}
        />
      </div>
    </div>
  );
}
