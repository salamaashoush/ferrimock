import { clamp, inside, type Light, mix, type RGB, seen } from './prism';

/** Requests of every protocol on their way through the mark. */

export interface Passage {
  name: string;
  color: RGB;
  /** The same on paper, where light colours are not read. */
  ink: RGB;
  ask: string;
  answer: string;
  /** What is found out about it, and how sure that is. */
  check: string;
  verdict: 'proved' | 'sampled';
}

export const PASSAGES: Passage[] = [
  {
    name: 'HTTP',
    color: [52, 211, 153],
    ink: [4, 120, 87],
    ask: 'GET /orders/42',
    answer: '200  { "status": "paid" }',
    check: 'paid before it ships',
    verdict: 'proved',
  },
  {
    name: 'GraphQL',
    color: [167, 139, 250],
    ink: [109, 40, 217],
    ask: 'order(id: 42) { total }',
    answer: '{ "order": { "total": 40 } }',
    check: 'fits the schema',
    verdict: 'proved',
  },
  {
    name: 'WebSocket',
    color: [34, 211, 238],
    ink: [3, 105, 161],
    ask: 'subscribe: order 42',
    answer: '{ "status": "shipped" }',
    check: 'every mock is reached',
    verdict: 'proved',
  },
  {
    name: 'MCP',
    color: [251, 191, 36],
    ink: [161, 88, 5],
    ask: 'tools/call  ship_order',
    answer: '{ "shipped": 42 }',
    check: 'MCP 2026-07-28',
    verdict: 'sampled',
  },
  {
    name: 'LLM',
    color: [251, 113, 133],
    ink: [190, 18, 60],
    ask: 'POST /v1/messages',
    answer: '"Order 42 is on its way."',
    check: 'stream in order',
    verdict: 'sampled',
  },
];

export interface Stage {
  width: number;
  height: number;
  /** Runs from above where there is more height than width. */
  isTall: boolean;
  isDark: boolean;
  /** The middle and the side of the canvas of the mark. */
  mark: { x: number; y: number; side: number };
  view: { yaw: number; pitch: number; roll: number; scale: number };
  /** Size of the smaller text, in pixels. */
  text: number;
  mono: string;
}

/** A request begins each time this many seconds have gone. */
export const EVERY = 1.15;
const IN = 0.85;
const THROUGH = 0.8;
const OUT = 0.55;
export const WHOLE = IN + THROUGH + OUT;

export function setStage(
  width: number,
  height: number,
  isTall: boolean,
  isDark: boolean,
  mono: string,
): Stage {
  const side = isTall ? Math.min(width * 0.82, height * 0.5) : height * 1.12;
  return {
    width,
    height,
    isTall,
    isDark,
    mark: {
      x: width * (isTall ? 0.5 : 0.47),
      y: height * (isTall ? 0.43 : 0.5),
      side,
    },
    view: {
      yaw: -0.42,
      pitch: 0.26,
      roll: isTall ? -Math.PI / 2 : 0,
      scale: 0.72,
    },
    text: isTall ? Math.max(10, width * 0.0285) : Math.max(11, width * 0.0112),
    mono,
  };
}

const ease = (x: number) => 1 - (1 - x) ** 3;
const soft = (x: number) => x * x * (3 - 2 * x);

/** The lights that are inside the mark at a moment. */
export function lightsAt(time: number): Light[] {
  const lights: Light[] = [];
  const last = Math.floor(time / EVERY);
  for (let n = Math.max(0, last - 3); n <= last; n++) {
    const way = (time - n * EVERY - IN) / THROUGH;
    if (way < -0.25 || way > 1.25) continue;
    const color = PASSAGES[n % PASSAGES.length]?.color as RGB;
    const power = clamp((way + 0.25) * 4) * clamp((1.25 - way) * 4);
    for (const side of ['up', 'down'] as const) {
      const [x, y] = inside(clamp(way), side);
      if (side === 'down' && way < 0.45) continue;
      lights.push({ x, y, color, power });
    }
  }
  return lights;
}

type Point = readonly [number, number];

export function drawFlow(
  c: CanvasRenderingContext2D,
  stage: Stage,
  time: number,
) {
  const { width, height, isTall, isDark, mark, view, text } = stage;
  const paint = (color: RGB, alpha: number) =>
    `rgba(${color.join(',')},${alpha})`;
  const ink: RGB = isDark ? [241, 245, 249] : [11, 19, 32];
  const quiet: RGB = isDark ? [148, 163, 184] : [71, 85, 105];
  const wire: RGB = isDark ? [71, 98, 122] : [150, 170, 190];
  const card = isDark ? 'rgba(11,17,26,0.92)' : 'rgba(255,255,255,0.95)';
  const tint = (passage: Passage) => (isDark ? passage.color : passage.ink);
  const spot = (at: Point): Point => {
    const [x, y] = seen(at, view);
    return [mark.x + (x * mark.side) / 2, mark.y + (y * mark.side) / 2];
  };
  /** Along the way of a request, and across it. */
  const lay = (along: number, across: number): Point =>
    isTall
      ? [across * width, along * height]
      : [along * width, across * height];

  c.clearRect(0, 0, width, height);
  c.lineCap = 'round';
  c.lineJoin = 'round';
  const inlet = spot([1, 32]);
  const outlets = { up: spot([52, 7]), down: spot([52, 57]) };
  // On its side, the branch that is seen to the left is the lower one.
  const answers = isTall ? outlets.down : outlets.up;
  const checks = isTall ? outlets.up : outlets.down;

  const curve = (from: Point, to: Point, k: number): Point => {
    const [a, b] = isTall
      ? [
          [from[0], mix(from[1], to[1], 0.6)],
          [to[0], mix(from[1], to[1], 0.4)],
        ]
      : [
          [mix(from[0], to[0], 0.6), from[1]],
          [mix(from[0], to[0], 0.4), to[1]],
        ];
    const j = 1 - k;
    const at = (i: 0 | 1) =>
      j ** 3 * from[i] +
      3 * j * j * k * (a?.[i] ?? 0) +
      3 * j * k * k * (b?.[i] ?? 0) +
      k ** 3 * to[i];
    return [at(0), at(1)];
  };
  const trace = (
    from: Point,
    to: Point,
    start: number,
    end: number,
    size: number,
    style: string,
  ) => {
    c.beginPath();
    for (let i = 0; i <= 28; i++) {
      const [x, y] = curve(from, to, mix(start, end, i / 28));
      if (i === 0) c.moveTo(x, y);
      else c.lineTo(x, y);
    }
    c.lineWidth = size;
    c.strokeStyle = style;
    c.stroke();
  };
  const light = (from: Point, to: Point, k: number, color: RGB) => {
    if (k <= 0 || k >= 1.35) return;
    const [head, tail] = [clamp(k), clamp(k - 0.38)];
    for (const [size, alpha] of [
      [text * 0.95, 0.12],
      [text * 0.42, 0.34],
      [text * 0.2, 1],
    ] as const) {
      trace(from, to, tail, head, size, paint(color, alpha));
    }
    if (k > 1) return;
    const [x, y] = curve(from, to, head);
    const glow = c.createRadialGradient(x, y, 0, x, y, text * 1.7);
    glow.addColorStop(0, paint(isDark ? [255, 255, 255] : color, 0.95));
    glow.addColorStop(0.2, paint(color, 0.75));
    glow.addColorStop(1, paint(color, 0));
    c.fillStyle = glow;
    c.beginPath();
    c.arc(x, y, text * 1.7, 0, 7);
    c.fill();
  };
  const box = (
    x: number,
    y: number,
    w: number,
    h: number,
    border: string,
    fill: string = card,
  ) => {
    c.beginPath();
    c.roundRect(x, y, w, h, text * 0.72);
    c.fillStyle = fill;
    c.fill();
    c.lineWidth = Math.max(1, text * 0.09);
    c.strokeStyle = border;
    c.stroke();
  };
  const say = (
    words: string,
    x: number,
    y: number,
    color: RGB,
    alpha = 1,
    size = text,
    weight = 500,
  ) => {
    c.font = `${weight} ${size}px ${stage.mono}`;
    c.fillStyle = paint(color, alpha);
    c.fillText(words, x, y);
  };
  c.textBaseline = 'middle';

  const count = PASSAGES.length;
  const born = clamp(time / 0.7);
  const pad = text * 0.95;
  const chip = isTall
    ? { w: width * 0.178, h: text * 2.5 }
    : { w: width * 0.208, h: text * 3.9 };
  const doors = PASSAGES.map((passage, index): Point => {
    const across = (index + 0.5) / count;
    if (isTall) return [width * mix(0, 1, across), chip.h];
    const middle = height * mix(0.045, 0.955, across);
    c.globalAlpha = 1;
    return [chip.w, passage ? middle : middle];
  });

  // The wires, before anything runs in them.
  const faint = 0.55 * born;
  for (const door of doors) {
    trace(door, inlet, 0, ease(born), text * 0.13, paint(wire, faint));
  }
  const stack = isTall
    ? { w: width * 0.485, h: text * 2.75, gap: text * 0.6 }
    : { w: width * 0.262, h: text * 2.9, gap: text * 0.75 };
  const exits = {
    answers: isTall
      ? lay(0.735, 0.2425)
      : ([width - stack.w, height * 0.31] as Point),
    checks: isTall
      ? lay(0.735, 0.7575)
      : ([width - stack.w, height * 0.69] as Point),
  };
  trace(answers, exits.answers, 0, ease(born), text * 0.13, paint(wire, faint));
  trace(checks, exits.checks, 0, ease(born), text * 0.13, paint(wire, faint));

  const latest = Math.floor(time / EVERY);
  for (let n = Math.max(0, latest - 4); n <= latest; n++) {
    const passage = PASSAGES[n % count];
    const door = doors[n % count];
    if (!passage || !door) continue;
    const age = time - n * EVERY;
    light(
      door,
      inlet,
      soft(clamp(age / IN)) + clamp((age - IN) / 0.35) * 0.4,
      tint(passage),
    );
    const out = (age - IN - THROUGH) / OUT;
    if (out > 0) {
      const k = soft(clamp(out)) + clamp(out - 1) * 0.6;
      light(answers, exits.answers, k, tint(passage));
      light(checks, exits.checks, k, tint(passage));
    }
  }

  for (const [index, passage] of PASSAGES.entries()) {
    const door = doors[index] as Point;
    const mine = Math.floor((time / EVERY - index) / count) * count + index;
    const age = mine < 0 ? 99 : time - mine * EVERY;
    const lit = age < 0.12 ? age / 0.12 : Math.exp(-(age - 0.12) * 1.5);
    const come = ease(clamp((time - index * 0.05) / 0.5));
    c.globalAlpha = come;
    const x = isTall ? door[0] - chip.w / 2 : 0;
    const y = isTall ? 0 : door[1] - chip.h / 2;
    const color = tint(passage);
    box(x, y, chip.w, chip.h, paint(color, 0.3 + lit * 0.7));
    if (lit > 0.02)
      box(x, y, chip.w, chip.h, paint(color, 0), paint(color, lit * 0.13));
    if (isTall) {
      c.textAlign = 'center';
      say(
        passage.name === 'WebSocket' ? 'WS' : passage.name,
        door[0],
        chip.h / 2,
        color,
        1,
        text,
        700,
      );
      c.textAlign = 'left';
    } else {
      say(passage.name, x + pad, y + chip.h * 0.31, color, 1, text * 1.02, 700);
      say(
        passage.ask,
        x + pad,
        y + chip.h * 0.69,
        lit > 0.3 ? ink : quiet,
        1,
        text * 0.92,
        450,
      );
    }
  }
  c.globalAlpha = 1;

  // What came out, the newest beside the mark.
  const done = (time - WHOLE) / EVERY;
  const shown = isTall ? 4 : 3;
  for (const kind of ['answers', 'checks'] as const) {
    const [ex, ey] = exits[kind];
    const goes = isTall || kind === 'checks' ? 1 : -1;
    const newest = Math.floor(done);
    const slide = ease(clamp((done - newest) * EVERY * 3.2));
    for (let back = shown; back >= 0; back--) {
      const n = newest - back;
      const passage = PASSAGES[((n % count) + count) % count];
      if (n < 0 || !passage) continue;
      const row = back - (1 - slide);
      const alpha =
        (back === 0 ? slide : 1) *
        clamp(shown - row) *
        (1 - Math.max(0, row) * 0.16);
      if (alpha <= 0.01) continue;
      const x = isTall ? ex - stack.w / 2 : ex;
      const y =
        (isTall ? ey : ey - stack.h / 2) +
        goes * Math.max(row, back === 0 ? 0 : -1) * (stack.h + stack.gap);
      c.globalAlpha = clamp(alpha);
      const color = tint(passage);
      box(x, y, stack.w, stack.h, paint(color, back === 0 ? 0.75 : 0.26));
      c.save();
      c.beginPath();
      c.rect(x, y, stack.w - pad * 0.6, stack.h);
      c.clip();
      const middle = y + stack.h / 2;
      const size = isTall ? text * 0.86 : text * 0.95;
      if (kind === 'answers') {
        c.fillStyle = paint(color, 1);
        c.beginPath();
        c.arc(x + pad, middle, text * 0.24, 0, 7);
        c.fill();
        say(passage.answer, x + pad * 1.85, middle, ink, 1, size);
      } else {
        const proved = passage.verdict === 'proved';
        const sure: RGB = proved
          ? isDark
            ? [52, 211, 153]
            : [4, 120, 87]
          : quiet;
        say(
          proved ? '✓' : '~',
          x + pad * 0.75,
          middle,
          sure,
          1,
          text * 1.05,
          700,
        );
        say(passage.check, x + pad * 2.1, middle, ink, 1, size);
        if (!isTall) {
          c.textAlign = 'right';
          say(
            passage.verdict,
            x + stack.w - pad * 0.95,
            middle,
            sure,
            1,
            text * 0.8,
            600,
          );
          c.textAlign = 'left';
        }
      }
      c.restore();
    }
  }
  c.globalAlpha = 1;
  const titles = ease(clamp((time - 0.5) / 0.6));
  const label = (words: string, [x, y]: Point) =>
    say(
      words,
      isTall ? x - stack.w / 2 : x,
      y,
      quiet,
      titles,
      text * 0.86,
      600,
    );
  if (isTall) {
    label('IT ANSWERS', [exits.answers[0], exits.answers[1] - text * 1.3]);
    label('AND CHECKS', [exits.checks[0], exits.checks[1] - text * 1.3]);
  } else {
    label('IT ANSWERS', [exits.answers[0], exits.answers[1] + stack.h]);
    label('AND IT CHECKS', [exits.checks[0], exits.checks[1] - stack.h]);
  }
}
