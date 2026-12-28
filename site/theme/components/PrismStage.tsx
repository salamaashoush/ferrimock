import { useEffect, useRef } from 'react';
import { drawFlow, lightsAt, type Stage, setStage } from '../scene/flow';
import { createPrism, mix } from '../scene/prism';
import { useScene } from './useScene';

/** Requests of five protocols run through the mark, which answers and checks. */
export function PrismStage() {
  const { ref, isShown, isStill } = useScene<HTMLDivElement>('80px');
  const flow = useRef<HTMLCanvasElement>(null);
  const glass = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const [under, over] = [flow.current, glass.current];
    const frame = ref.current;
    const context = under?.getContext('2d');
    if (!under || !over || !frame || !context) return;
    const prism = createPrism(over);
    over.classList.toggle('is-missing', !prism);
    const mono = `${getComputedStyle(frame).getPropertyValue('--rp-font-family-mono') || 'monospace'}`;
    const density = Math.min(2, window.devicePixelRatio || 1);
    const root = document.documentElement.classList;
    let stage: Stage;
    const lay = () => {
      const [width, height] = [frame.clientWidth, frame.clientHeight];
      stage = setStage(
        width,
        height,
        width < 720,
        root.contains('dark') || root.contains('rp-dark'),
        mono,
      );
      under.width = Math.round(width * density);
      under.height = Math.round(height * density);
      context.setTransform(density, 0, 0, density, 0, 0);
      const { x, y, side } = stage.mark;
      Object.assign(over.style, {
        left: `${x - side / 2}px`,
        top: `${y - side / 2}px`,
        width: `${side}px`,
        height: `${side}px`,
      });
      prism?.resize(Math.round(side * density), Math.round(side * density));
    };
    lay();
    const sized = new ResizeObserver(lay);
    sized.observe(frame);
    const themed = new MutationObserver(lay);
    themed.observe(document.documentElement, { attributeFilter: ['class'] });

    const lean = { x: 0, y: 0, toX: 0, toY: 0 };
    const follow = (event: PointerEvent) => {
      const box = frame.getBoundingClientRect();
      lean.toX = (event.clientX - box.left) / box.width - 0.5;
      lean.toY = (event.clientY - box.top) / box.height - 0.5;
    };
    window.addEventListener('pointermove', follow, { passive: true });

    let running = 0;
    let began = 0;
    const draw = (now: number) => {
      began ||= now;
      const time = isStill ? 6.55 : (now - began) / 1000;
      lean.x = mix(lean.x, lean.toX, 0.06);
      lean.y = mix(lean.y, lean.toY, 0.06);
      const sway = isStill ? 0 : 1;
      stage.view.yaw =
        -0.4 + lean.x * 0.55 + Math.sin(time * 0.45) * 0.09 * sway;
      stage.view.pitch =
        0.24 + lean.y * 0.4 + Math.cos(time * 0.38) * 0.06 * sway;
      drawFlow(context, stage, time);
      prism?.draw({
        time,
        ...stage.view,
        isDark: stage.isDark,
        lights: lightsAt(time),
      });
      if (isShown && !isStill) running = requestAnimationFrame(draw);
    };
    running = requestAnimationFrame(draw);
    return () => {
      cancelAnimationFrame(running);
      sized.disconnect();
      themed.disconnect();
      window.removeEventListener('pointermove', follow);
    };
  }, [isShown, isStill, ref]);

  return (
    <div
      className="fm-stage"
      ref={ref}
      role="img"
      aria-label="Requests over HTTP, GraphQL, WebSocket, MCP and LLM protocols run into ferrimock. It answers each one, and checks it."
    >
      <canvas ref={flow} className="fm-stage-flow" />
      <canvas ref={glass} className="fm-stage-glass" />
    </div>
  );
}
