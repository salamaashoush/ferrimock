import { useEffect, useRef, useState } from 'react';
import { ARCS, arcAt, drawRings, route, STATES } from '../scene/rings';
import { useScene } from './useScene';

/** Every order of two events as rings, which the pointer can ask. */
export function OrderRings() {
  const { ref, isShown, isStill } = useScene<HTMLDivElement>('-8% 0px');
  const canvas = useRef<HTMLCanvasElement>(null);
  const began = useRef(0);
  const [way, setWay] = useState<number[]>([]);
  const chosen = useRef<number[]>([]);
  chosen.current = way;

  useEffect(() => {
    const element = canvas.current;
    const context = element?.getContext('2d');
    if (!element || !context || !isShown) return;
    let running = 0;
    const density = Math.min(2, window.devicePixelRatio || 1);
    const draw = (now: number) => {
      began.current ||= now;
      const side = element.clientWidth;
      if (element.width !== Math.round(side * density)) {
        element.width = Math.round(side * density);
        element.height = element.width;
      }
      const root = document.documentElement.classList;
      context.setTransform(density, 0, 0, density, 0, 0);
      context.clearRect(0, 0, side, side);
      drawRings(context, {
        x: side / 2,
        y: side / 2,
        radius: side * 0.47,
        time: isStill ? 2.4 : (now - began.current) / 1000,
        isDark: root.contains('dark') || root.contains('rp-dark'),
        chosen: chosen.current,
      });
      running = requestAnimationFrame(draw);
    };
    running = requestAnimationFrame(draw);
    return () => cancelAnimationFrame(running);
  }, [isShown, isStill]);

  const ask = (event: React.PointerEvent<HTMLCanvasElement>) => {
    const box = event.currentTarget.getBoundingClientRect();
    const half = box.width / 2;
    const found = arcAt(
      (event.clientX - box.left - half) / (box.width * 0.47),
      (event.clientY - box.top - half) / (box.width * 0.47),
    );
    const last = chosen.current[chosen.current.length - 1] ?? null;
    if (found !== last) setWay(found === null ? [] : route(found));
  };

  const last = ARCS[way[way.length - 1] ?? -1];
  return (
    <div className="fm-rings" ref={ref}>
      <div className="fm-rings-disc">
        <canvas
          ref={canvas}
          onPointerMove={ask}
          onPointerLeave={() => setWay([])}
          role="img"
          aria-label="Rings of every order in which an order can be paid and shipped, seven events deep. None ships before it is paid."
        />
        <p aria-hidden="true">
          <b>{last ? STATES[last.state] : '254'}</b>
          <span>
            {last ? 'is where it ends' : 'requests, none ships unpaid'}
          </span>
        </p>
      </div>
      <p className="fm-rings-way" aria-hidden="true">
        {last ? (
          way.map((index) => (
            <span
              key={index}
              className={ARCS[index]?.isTaken ? 'is-taken' : 'is-refused'}
            >
              {ARCS[index]?.event}
            </span>
          ))
        ) : (
          <>
            <i className="is-draft">draft</i>
            <i className="is-paid">paid</i>
            <i className="is-shipped">shipped</i>
            <em>Point at a ring to ask for its requests</em>
          </>
        )}
      </p>
    </div>
  );
}
