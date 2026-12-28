import { clamp, type RGB } from './prism';

/** Every order in which a client can pay and ship, seven times over: a ring for
 * each time, halved for each choice, in the colour of the state it leads to. */

export interface Arc {
  parent: number;
  level: number;
  /** Of the whole turn, from the top. */
  from: number;
  to: number;
  event: 'pay' | 'ship';
  isTaken: boolean;
  state: number;
}

export const DEEP = 7;
export const STATES = ['draft', 'paid', 'shipped'];

function grow(): Arc[] {
  const arcs: Arc[] = [];
  const split = (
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
      const next = isTaken ? state + 1 : state;
      const [low, high] = event === 'pay' ? [from, middle] : [middle, to];
      const index = arcs.length;
      arcs.push({
        parent,
        level,
        from: low,
        to: high,
        event,
        isTaken,
        state: next,
      });
      split(index, next, level + 1, low, high);
    }
  };
  split(-1, 0, 0, 0, 1);
  return arcs;
}

export const ARCS = grow();

/** The arcs from the middle to this one. */
export function route(index: number): number[] {
  const way: number[] = [];
  for (let at = index; at >= 0; at = ARCS[at]?.parent ?? -1) way.unshift(at);
  return way;
}

const HOLE = 0.27;
const inner = (level: number) => HOLE + ((1 - HOLE) * level) / DEEP;

/** The arc at a place, in units of the radius and from the middle. */
export function arcAt(x: number, y: number): number | null {
  const away = Math.hypot(x, y);
  if (away < HOLE || away > 1) return null;
  const level = Math.min(
    DEEP - 1,
    Math.floor(((away - HOLE) / (1 - HOLE)) * DEEP),
  );
  const turn = (Math.atan2(x, -y) / (Math.PI * 2) + 1) % 1;
  const index = ARCS.findIndex(
    (arc) => arc.level === level && turn >= arc.from && turn < arc.to,
  );
  return index < 0 ? null : index;
}

export interface RingView {
  x: number;
  y: number;
  radius: number;
  /** Seconds since it began to open. */
  time: number;
  isDark: boolean;
  chosen: readonly number[];
}

const ease = (x: number) => 1 - (1 - x) ** 4;

export function drawRings(c: CanvasRenderingContext2D, view: RingView) {
  const { x, y, radius, time, isDark, chosen } = view;
  const colors: RGB[] = isDark
    ? [
        [84, 104, 128],
        [52, 211, 153],
        [34, 211, 238],
      ]
    : [
        [128, 146, 168],
        [5, 150, 105],
        [2, 132, 199],
      ];
  const paint = (color: RGB, alpha: number) =>
    `rgba(${color.join(',')},${alpha})`;
  // A light that goes round once all is open, as a lighthouse does.
  const sweep = ((time - 2.4) * 0.16) % 1;
  for (const [index, arc] of ARCS.entries()) {
    const middle = (arc.from + arc.to) / 2;
    const open = ease(clamp((time - arc.level * 0.17 - middle * 0.75) / 0.6));
    if (open <= 0) continue;
    const isChosen = chosen.includes(index);
    const gap = Math.min(0.0022, (arc.to - arc.from) * 0.09) / inner(arc.level);
    const start = (arc.from + gap - 0.25) * Math.PI * 2;
    const end =
      (arc.from + gap - 0.25 + (arc.to - arc.from - gap * 2) * open) *
      Math.PI *
      2;
    const [low, high] = [
      radius * (inner(arc.level) + 0.006),
      radius * (inner(arc.level + 1) - 0.006),
    ];
    const behind = (sweep - middle + 1) % 1;
    const passed = time > 2.4 ? Math.exp(-behind * 16) : 0;
    const base = arc.isTaken ? 0.96 : 0.2 + passed * 0.22;
    const alpha = chosen.length > 0 ? (isChosen ? 1 : base * 0.32) : base;
    const color = colors[arc.state] as RGB;
    c.beginPath();
    c.arc(x, y, high, start, end);
    c.arc(x, y, low, end, start, true);
    c.closePath();
    if (arc.isTaken && (chosen.length === 0 || isChosen)) {
      c.shadowColor = paint(color, isDark ? 0.6 : 0.25);
      c.shadowBlur = radius * 0.05;
    }
    c.fillStyle = paint(color, alpha * open);
    c.fill();
    c.shadowBlur = 0;
    if (isChosen) {
      c.lineWidth = Math.max(1.5, radius * 0.008);
      c.strokeStyle = isDark ? '#ffffff' : '#0b1320';
      c.stroke();
    }
  }
}
