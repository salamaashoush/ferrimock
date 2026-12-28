import { useEffect, useRef, useState } from 'react';
import { useScene } from './useScene';

type Point = readonly [number, number];
type Color = readonly [number, number, number];

interface Twig {
  parent: number;
  level: number;
  /** Between 0 and 1, from the first leaf to the last. */
  angle: number;
  event: 'pay' | 'ship';
  isTaken: boolean;
  state: number;
  path: Point[];
}

const DEEP = 7;
const STATES = ['draft', 'paid', 'shipped'];

/** What a client does next, pay or ship, seven times over. An event that is
 * refused leaves the order where it was. */
function grow(): Twig[] {
  const twigs: Twig[] = [];
  const branch = (
    parent: number,
    state: number,
    level: number,
    from: number,
    to: number,
  ) => {
    if (level === DEEP) return;
    const middle = (from + to) / 2;
    for (const event of ['pay', 'ship'] as const) {
      const isTaken = event === 'pay' ? state === 0 : state === 1;
      const [low, high] = event === 'pay' ? [from, middle] : [middle, to];
      const next = isTaken ? state + 1 : state;
      const index = twigs.length;
      twigs.push({
        parent,
        level,
        angle: (low + high) / 2,
        event,
        isTaken,
        state: next,
        path: [],
      });
      branch(index, next, level + 1, low, high);
    }
  };
  branch(-1, 0, 0, 0, 1);
  return twigs;
}

const TWIGS = grow();
const LEAVES = TWIGS.map((twig, index) => ({ twig, index })).filter(
  ({ twig }) => twig.level === DEEP - 1,
);

const mix = (a: number, b: number, x: number) => a + (b - a) * x;
const clamp = (x: number) => Math.min(1, Math.max(0, x));
const ease = (x: number) => 1 - (1 - x) ** 4;
const soft = (x: number) => x * x * (3 - 2 * x);
const css = (color: Color, alpha: number) =>
  `rgba(${color.join(',')},${alpha})`;

/** The way from the root to a twig. */
function route(index: number): number[] {
  const way: number[] = [];
  for (let at = index; at >= 0; at = TWIGS[at]?.parent ?? -1) way.unshift(at);
  return way;
}

const ring = (level: number) => (level / DEEP) ** 0.86;

/** Every order of two events, drawn as a fan that the pointer can ask. */
export function OrderFan() {
  const { ref, isShown, isStill } = useScene<HTMLDivElement>('0px');
  const canvas = useRef<HTMLCanvasElement>(null);
  const asked = useRef<number | null>(null);
  const [way, setWay] = useState<number[]>([]);

  useEffect(() => {
    const element = canvas.current;
    const context = element?.getContext('2d');
    if (!element || !context || !isShown) return;
    let width = 0;
    let height = 0;
    let root: Point = [0, 0];

    const lay = () => {
      const box = element.getBoundingClientRect();
      const density = Math.min(2, window.devicePixelRatio || 1);
      width = box.width;
      height = box.height;
      element.width = Math.round(width * density);
      element.height = Math.round(height * density);
      context.setTransform(density, 0, 0, density, 0, 0);
      root = [width * 0.07, height * 0.53];
      const reach: Point = [width * 0.88, height * 0.72];
      const spot = (distance: number, angle: number): Point => {
        const turn = mix(-0.72, 0.66, angle);
        return [
          root[0] + Math.cos(turn) * distance * reach[0],
          root[1] + Math.sin(turn) * distance * reach[1],
        ];
      };
      for (const twig of TWIGS) {
        const before = TWIGS[twig.parent]?.angle ?? 0.5;
        twig.path = Array.from({ length: 13 }, (_, step) =>
          spot(
            mix(ring(twig.level), ring(twig.level + 1), step / 12),
            mix(before, twig.angle, soft(step / 12)),
          ),
        );
      }
    };
    lay();
    const sized = new ResizeObserver(lay);
    sized.observe(element);

    const began = performance.now();
    let frame = 0;
    // Requests on their way: each has a leaf that it goes to.
    const travellers = Array.from({ length: 7 }, (_, index) => ({
      way: route(LEAVES[(index * 37) % LEAVES.length]?.index ?? 0),
      since: 2.4 + index * 0.55,
    }));

    const line = (
      path: Point[],
      until: number,
      size: number,
      style: string,
    ) => {
      const last = Math.max(1, Math.round((path.length - 1) * until));
      context.beginPath();
      for (let i = 0; i <= last; i++) {
        const [x, y] = path[i] as Point;
        if (i === 0) context.moveTo(x, y);
        else context.lineTo(x, y);
      }
      context.lineWidth = size;
      context.strokeStyle = style;
      context.stroke();
    };
    const dot = (x: number, y: number, size: number, style: string) => {
      context.fillStyle = style;
      context.beginPath();
      context.arc(x, y, size, 0, 7);
      context.fill();
    };
    const glow = (
      x: number,
      y: number,
      size: number,
      color: Color,
      k: number,
    ) => {
      const light = context.createRadialGradient(x, y, 0, x, y, size);
      light.addColorStop(0, css(color, k));
      light.addColorStop(1, css(color, 0));
      dot(x, y, size, light as unknown as string);
    };

    const draw = (now: number) => {
      const t = isStill ? 60 : (now - began) / 1000;
      const root_ = document.documentElement.classList;
      const isDark = root_.contains('dark') || root_.contains('rp-dark');
      const mint: Color = isDark ? [52, 211, 153] : [5, 150, 105];
      const cyan: Color = isDark ? [34, 211, 238] : [2, 132, 199];
      const quiet: Color = isDark ? [90, 128, 150] : [100, 130, 155];
      const hot: Color = isDark ? [255, 255, 255] : [4, 60, 52];
      context.clearRect(0, 0, width, height);
      context.lineCap = 'round';
      context.lineJoin = 'round';

      const chosen = asked.current === null ? [] : route(asked.current);
      const dim = chosen.length > 0 ? 0.35 : 1;
      for (const [index, twig] of TWIGS.entries()) {
        const grown = ease(
          clamp(
            (t - 0.25 - twig.level * 0.2 - Math.abs(twig.angle - 0.5) * 0.3) /
              0.45,
          ),
        );
        if (grown <= 0) continue;
        const isChosen = chosen.includes(index);
        const reached = ring(twig.level + 1);
        const color = twig.isTaken ? (reached > 0.55 ? cyan : mint) : quiet;
        const thin = mix(2.2, 0.8, twig.level / (DEEP - 1));
        const alpha = isChosen ? 1 : (twig.isTaken ? 0.92 : 0.36) * dim;
        if (twig.isTaken || isChosen) {
          line(
            twig.path,
            grown,
            thin * 5,
            css(color, 0.1 * (isChosen ? 2.4 : dim)),
          );
        }
        line(twig.path, grown, isChosen ? thin + 1.2 : thin, css(color, alpha));
        const [x, y] = twig.path[twig.path.length - 1] as Point;
        const isLeaf = twig.level === DEEP - 1;
        if (grown > 0.9 && (isLeaf || twig.isTaken || isChosen)) {
          const tint =
            twig.state === 2 ? cyan : twig.state === 1 ? mint : quiet;
          if (twig.isTaken) glow(x, y, 15, tint, 0.34 * dim);
          dot(x, y, twig.isTaken ? 3 : isChosen ? 2.6 : 1.35, css(tint, dim));
        }
      }

      for (const traveller of travellers) {
        if (isStill || chosen.length > 0) break;
        const age = (t - traveller.since) / 0.36;
        if (age < 0) continue;
        const at = Math.floor(age);
        const twig = TWIGS[traveller.way[at] ?? -1];
        if (!twig) {
          const leaf = LEAVES[Math.floor(Math.random() * LEAVES.length)];
          traveller.way = route(leaf?.index ?? 0);
          traveller.since = t + 0.2 + Math.random() * 1.4;
          continue;
        }
        const tint = twig.isTaken ? mint : cyan;
        for (let tail = 9; tail >= 0; tail--) {
          const place = clamp(age - at - tail * 0.035) * (twig.path.length - 1);
          const from = twig.path[Math.floor(place)] as Point;
          const to = twig.path[Math.ceil(place)] as Point;
          const k = place - Math.floor(place);
          dot(
            mix(from[0], to[0], k),
            mix(from[1], to[1], k),
            3.1 - tail * 0.24,
            css(tail === 0 ? hot : tint, (1 - tail / 10) * 0.9),
          );
        }
      }

      const beat = isStill ? 0 : Math.sin(t * 2.4) * 0.5 + 0.5;
      glow(root[0], root[1], 34, mint, 0.3 + beat * 0.14);
      context.strokeStyle = css(mint, 0.55);
      context.lineWidth = 1.6;
      context.beginPath();
      context.arc(root[0], root[1], 11 + beat * 1.5, 0, 7);
      context.stroke();
      dot(root[0], root[1], 5, css(hot, 1));
      frame = requestAnimationFrame(draw);
    };
    frame = requestAnimationFrame(draw);
    return () => {
      cancelAnimationFrame(frame);
      sized.disconnect();
    };
  }, [isShown, isStill]);

  /** The leaf that is nearest to the pointer. */
  const ask = (event: React.PointerEvent<HTMLCanvasElement>) => {
    const box = event.currentTarget.getBoundingClientRect();
    const [x, y] = [event.clientX - box.left, event.clientY - box.top];
    let best = { index: -1, away: 90 };
    for (const [index, twig] of TWIGS.entries()) {
      const end = twig.path[twig.path.length - 1];
      if (!end) continue;
      const away = Math.hypot(end[0] - x, end[1] - y);
      if (away < best.away) best = { index, away };
    }
    if (best.index < 0) return leave();
    if (best.index !== asked.current) {
      asked.current = best.index;
      setWay(route(best.index));
    }
  };
  const leave = () => {
    asked.current = null;
    setWay([]);
  };

  const last = TWIGS[way[way.length - 1] ?? -1];
  return (
    <div className="fm-fan" ref={ref}>
      <canvas
        ref={canvas}
        className="fm-fan-canvas"
        onPointerMove={ask}
        onPointerLeave={leave}
        role="img"
        aria-label="A tree of every order in which an order can be paid and shipped, seven events deep. No path ships before it pays."
      />
      <p className="fm-fan-note" aria-hidden="true">
        {last ? (
          <>
            {way.map((index) => {
              const twig = TWIGS[index];
              return (
                <span
                  key={index}
                  className={twig?.isTaken ? 'is-taken' : 'is-refused'}
                >
                  {twig?.event}
                </span>
              );
            })}
            <b>{STATES[last.state]}</b>
          </>
        ) : (
          <>
            <em>
              <i>pay</i> and <i>ship</i>, in every order.
            </em>
            <b>None ships before it pays.</b>
          </>
        )}
      </p>
    </div>
  );
}
