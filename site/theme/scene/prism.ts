/** The mark in glass, with light that runs in on one side and out on two.
 *
 * Drawn from a time alone, so that a film can ask for any moment of it. */

export type RGB = readonly [number, number, number];

/** Where a light is in the mark, in units of its 64 by 64 drawing. */
export interface Light {
  x: number;
  y: number;
  color: RGB;
  /** From 0 to 1. */
  power: number;
}

export interface PrismView {
  time: number;
  /** Turned to the side and up, in radians. */
  yaw: number;
  pitch: number;
  /** Turned on the page, in radians: a quarter lets the light in from above. */
  roll: number;
  /** How large the mark is in the shorter side of the canvas. */
  scale: number;
  isDark: boolean;
  lights: Light[];
}

const MOST = 8;

const VERTEX = `#version 300 es
in vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }`;

const FRAGMENT = `#version 300 es
precision highp float;
uniform vec2 size; uniform float time, yaw, pitch, roll, zoom, dark;
uniform vec4 lights[${MOST}]; uniform vec3 colors[${MOST}];
out vec4 result;

float line(vec2 p, vec2 a, vec2 b) {
  vec2 q = p - a, d = b - a;
  return length(q - d * clamp(dot(q, d) / dot(d, d), 0.0, 1.0));
}
float channel(vec2 p) {
  return min(line(p, vec2(-40.0, 0.0), vec2(-5.0, 0.0)),
    min(line(p, vec2(-5.0, 0.0), vec2(27.0, 32.0)), line(p, vec2(-5.0, 0.0), vec2(27.0, -32.0))));
}
float shape(vec3 p) {
  vec2 q = abs(mat2(0.7071, -0.7071, 0.7071, 0.7071) * p.xy) - 17.35;
  float outline = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - 4.0;
  float flat_ = max(outline, 3.5 - channel(p.xy));
  vec2 w = vec2(flat_ + 1.9, abs(p.z) - 6.0);
  return min(max(w.x, w.y), 0.0) + length(max(w, 0.0)) - 1.9;
}
vec3 normal(vec3 p) {
  vec2 e = vec2(0.02, -0.02);
  return normalize(e.xyy * shape(p + e.xyy) + e.yyx * shape(p + e.yyx) + e.yxy * shape(p + e.yxy) + e.xxx * shape(p + e.xxx));
}
// A dark room with two long lamps and a floor that glows a little.
vec3 room(vec3 d) {
  float lamp = smoothstep(0.10, 0.0, abs(d.y - 0.62 + 0.22 * d.x)) * smoothstep(0.95, 0.2, abs(d.x + 0.15));
  float strip = smoothstep(0.045, 0.0, abs(d.x - 0.74)) * smoothstep(0.9, 0.1, abs(d.y));
  vec3 base = mix(vec3(0.02, 0.05, 0.07), vec3(0.10, 0.22, 0.26), smoothstep(-0.7, 0.9, d.y));
  return base + vec3(1.0, 1.04, 1.06) * lamp * 1.9 + vec3(0.5, 0.95, 1.0) * strip * 1.1;
}
void main() {
  vec2 uv = (gl_FragCoord.xy * 2.0 - size) / min(size.x, size.y);
  uv = mat2(cos(roll), -sin(roll), sin(roll), cos(roll)) * uv;
  float cy = cos(yaw), sy = sin(yaw), cp = cos(pitch), sp = sin(pitch);
  mat3 turn = mat3(cy, 0.0, -sy, 0.0, 1.0, 0.0, sy, 0.0, cy) * mat3(1.0, 0.0, 0.0, 0.0, cp, sp, 0.0, -sp, cp);
  vec3 eye = turn * vec3(0.0, 0.0, 190.0), ray = turn * normalize(vec3(uv * 32.0 / zoom, -190.0));
  float far = 130.0; bool hit = false; vec3 p = eye;
  vec3 haze = vec3(0.0);
  for (int i = 0; i < 72; i++) {
    p = eye + ray * far; float d = shape(p);
    if (d < 0.015) { hit = true; break; }
    far += min(d * 0.92, 7.0); if (far > 260.0) break;
  }
  float seen = hit ? far : 260.0;
  // Lights shine through the air, as far as the glass does not hide them.
  for (int i = 0; i < ${MOST}; i++) {
    vec3 l = vec3(lights[i].xy, 0.0); float along = dot(l - eye, ray);
    float away = length(eye + ray * along - l), shown = along < seen + 2.0 ? 1.0 : 0.22;
    haze += colors[i] * lights[i].z * shown * (1.5 * exp(-away * away * 0.16) + 0.36 * exp(-away * 0.17));
  }
  vec3 color = vec3(0.0); float alpha = 0.0;
  if (hit) {
    vec3 n = normal(p), v = -ray, back = reflect(ray, n);
    float edge = pow(1.0 - max(dot(n, v), 0.0), 3.0), slope = clamp((p.x - p.y) / 58.0 + 0.5, 0.0, 1.0);
    vec3 mint = vec3(0.10, 0.90, 0.58), cyan = vec3(0.04, 0.72, 0.98);
    vec3 body = mix(mint, cyan, slope);
    vec3 key = normalize(turn * vec3(-0.45, 0.75, 0.62));
    float lit = max(dot(n, key), 0.0), wrap = 0.5 + 0.5 * dot(n, key);
    // Glass is lighter where it is thin, at the rim and along the cut.
    float rim = smoothstep(9.0, 0.0, channel(p.xy) - 3.5), front = smoothstep(0.7, 1.0, abs(n.z));
    color = body * (0.13 + 0.34 * wrap + 0.42 * lit + 0.20 * rim * front) + room(transpose(turn) * back) * (0.24 + 0.95 * edge);
    // The sheen of a window, which passes over the front as it turns.
    float pass_ = (p.x * 0.8 + p.y) / 40.0 + yaw * 1.9 + pitch * 1.2 + sin(time * 0.35) * 0.35;
    float sheen = smoothstep(0.34, 0.0, abs(pass_ - 0.42)) * 0.75 + smoothstep(0.07, 0.0, abs(pass_ + 0.12)) * 0.55;
    color += mix(vec3(0.55, 1.0, 0.86), vec3(0.66, 0.95, 1.0), slope) * sheen * front * 0.34;
    // Fine lines in the glass, that move as it turns.
    float grain = abs(fract((p.x + p.y) * 0.16 + back.x * 1.4 + time * 0.05) - 0.5);
    color += mix(mint, cyan, slope) * smoothstep(0.03, 0.0, grain) * 0.07;
    for (int i = 0; i < ${MOST}; i++) {
      vec3 to = vec3(lights[i].xy, 0.0) - p; float away = length(to);
      float falls = lights[i].z / (1.0 + away * away * 0.035);
      color += colors[i] * falls * (max(dot(n, to / away), 0.0) * 1.9 + 0.75 * exp(-away * 0.13));
    }
    color += mix(mint, cyan, slope) * edge * 0.5;
    alpha = 1.0;
  }
  color = color / (1.0 + color * 0.28);
  haze = haze / (1.0 + haze * 0.25);
  float glow = clamp(max(haze.r, max(haze.g, haze.b)), 0.0, 1.0);
  // On paper light cannot add, so it colours instead.
  color = color + haze * mix(0.55, 1.0, dark) * (hit ? 1.0 : 1.0);
  result = vec4(clamp(color, 0.0, 1.0), max(alpha, glow * mix(0.72, 1.0, dark)));
  if (!hit) result.rgb = min(result.rgb, vec3(result.a));
}`;

export interface Prism {
  resize(width: number, height: number): void;
  draw(view: PrismView): void;
  drop(): void;
}

/** `null` where the page cannot draw in three dimensions. */
export function createPrism(
  canvas: HTMLCanvasElement,
  /** Not where the processor would have to draw it. */
  isQuick = true,
): Prism | null {
  const gl = canvas.getContext('webgl2', {
    alpha: true,
    premultipliedAlpha: true,
    antialias: false,
    failIfMajorPerformanceCaveat: isQuick,
    preserveDrawingBuffer: true,
  });
  if (!gl) return null;
  const program = gl.createProgram();
  for (const [kind, source] of [
    [gl.VERTEX_SHADER, VERTEX],
    [gl.FRAGMENT_SHADER, FRAGMENT],
  ] as const) {
    const shader = gl.createShader(kind);
    if (!shader) return null;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
      console.warn(gl.getShaderInfoLog(shader));
      return null;
    }
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return null;
  // biome-ignore lint/correctness/useHookAtTopLevel: this is WebGL, not a hook.
  gl.useProgram(program);
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(
    gl.ARRAY_BUFFER,
    new Float32Array([-1, -1, 3, -1, -1, 3]),
    gl.STATIC_DRAW,
  );
  const at = gl.getAttribLocation(program, 'at');
  gl.enableVertexAttribArray(at);
  gl.vertexAttribPointer(at, 2, gl.FLOAT, false, 0, 0);
  const place = (name: string) => gl.getUniformLocation(program, name);
  const [size, time, yaw, pitch, roll, zoom, dark, lights, colors] = [
    'size',
    'time',
    'yaw',
    'pitch',
    'roll',
    'zoom',
    'dark',
    'lights',
    'colors',
  ].map(place);

  return {
    resize(width, height) {
      canvas.width = width;
      canvas.height = height;
      gl.viewport(0, 0, width, height);
    },
    draw(view) {
      const where = new Float32Array(MOST * 4);
      const what = new Float32Array(MOST * 3);
      for (const [index, light] of view.lights.slice(0, MOST).entries()) {
        where.set([light.x - 32, 32 - light.y, light.power, 0], index * 4);
        what.set(
          light.color.map((part) => (part / 255) ** 1.4),
          index * 3,
        );
      }
      gl.uniform2f(size as WebGLUniformLocation, canvas.width, canvas.height);
      gl.uniform1f(time as WebGLUniformLocation, view.time);
      gl.uniform1f(yaw as WebGLUniformLocation, view.yaw);
      gl.uniform1f(pitch as WebGLUniformLocation, view.pitch);
      gl.uniform1f(roll as WebGLUniformLocation, view.roll);
      gl.uniform1f(zoom as WebGLUniformLocation, view.scale);
      gl.uniform1f(dark as WebGLUniformLocation, view.isDark ? 1 : 0);
      gl.uniform4fv(lights as WebGLUniformLocation, where);
      gl.uniform3fv(colors as WebGLUniformLocation, what);
      gl.clearColor(0, 0, 0, 0);
      gl.clear(gl.COLOR_BUFFER_BIT);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
    },
    drop() {
      gl.getExtension('WEBGL_lose_context')?.loseContext();
    },
  };
}

/** Where light is that has gone some way through the mark: in from the left,
 * and at the middle to the two sides. */
export function inside(way: number, side: 'up' | 'down'): [number, number] {
  const turn = side === 'up' ? -1 : 1;
  if (way < 0.45) return [mix(0, 27, way / 0.45), 32];
  const k = (way - 0.45) / 0.55;
  return [27 + 24 * k, 32 + 24 * k * turn];
}

/** Where a place in the mark is seen, from the middle of the canvas, in halves
 * of its shorter side and with y down. */
export function seen(
  [x, y]: readonly [number, number],
  view: Pick<PrismView, 'yaw' | 'pitch' | 'roll' | 'scale'>,
): [number, number] {
  const [a, b] = [x - 32, 32 - y];
  const [cy, sy] = [Math.cos(view.yaw), Math.sin(view.yaw)];
  const [cp, sp] = [Math.cos(view.pitch), Math.sin(view.pitch)];
  const near = (190 * view.scale) / 32 / (190 - (a * cp * sy - b * sp));
  const [across, up] = [a * cy * near, (a * sp * sy + b * cp) * near];
  const [cr, sr] = [Math.cos(view.roll), -Math.sin(view.roll)];
  return [across * cr + up * sr, -(up * cr - across * sr)];
}

export const mix = (a: number, b: number, x: number) => a + (b - a) * x;
export const clamp = (x: number) => Math.min(1, Math.max(0, x));
