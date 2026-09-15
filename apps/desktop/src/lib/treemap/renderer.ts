// Draws a frame's tiles with WebGL2: one instanced draw call, whatever the
// tile count. Rects go to the GPU straight from the frame's Float32Array.

import { FLAG_READ_ERROR, FLAG_SCANNING, type Frame, Kind, NO_PARENT } from '../ipc';

/** Stripes on tiles still being scanned: period in CSS px, and drift in CSS px per second. */
const STRIPE_PERIOD = 14;
export const STRIPE_SPEED = 12;

const VERTEX = `#version 300 es
layout(location = 0) in vec2 a_corner;
layout(location = 1) in vec4 a_rect;
layout(location = 2) in vec4 a_color;
uniform vec2 u_scale;   // CSS px of the canvas per CSS px of the frame
uniform vec2 u_device;  // canvas size in device px
uniform float u_dpr;
out vec2 v_local;
out vec2 v_size;
out vec4 v_color;

void main() {
  // Snap edges to device pixels so neighbours meet without seams.
  vec2 p0 = floor(a_rect.xy * u_scale * u_dpr + 0.5);
  vec2 p1 = floor((a_rect.xy + a_rect.zw) * u_scale * u_dpr + 0.5);
  vec2 size = max(p1 - p0, vec2(1.0));
  vec2 pos = p0 + a_corner * size;
  v_local = a_corner * size;
  v_size = size;
  v_color = a_color;
  vec2 clip = pos / u_device * 2.0 - 1.0;
  gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
}`;

const FRAGMENT = `#version 300 es
precision mediump float;
in vec2 v_local;
in vec2 v_size;
in vec4 v_color;
uniform highp float u_dpr;  // shared with the vertex shader, so same precision
uniform float u_shift;  // stripe drift in CSS px, wrapped to one period
out vec4 out_color;

// v_color.a * 255: 0 file (cushion), 2 folder (flat), 4 merged small items
// (striped), plus 1 while still being scanned (drifting stripes instead)
void main() {
  vec3 rgb = v_color.rgb;
  float style = floor(v_color.a * 255.0 + 0.5);
  float kind = floor(style / 2.0);
  bool scanning = style - 2.0 * kind > 0.5;
  if (kind < 0.5) {
    vec2 c = v_local / v_size * 2.0 - 1.0;
    vec3 n = normalize(vec3(c * 0.8, 1.0));
    float light = dot(n, normalize(vec3(-0.45, -0.65, 1.0)));
    rgb *= 0.28 + 0.82 * light;
  } else if (scanning) {
    float d = (gl_FragCoord.x - gl_FragCoord.y) / u_dpr + u_shift;
    rgb *= mod(d, ${STRIPE_PERIOD}.0) < ${STRIPE_PERIOD / 2}.0 ? 1.3 : 1.0;
  } else if (kind > 1.5) {
    rgb *= mod(floor((gl_FragCoord.x + gl_FragCoord.y) / 4.0), 2.0) < 1.0 ? 0.92 : 1.0;
  }
  // 1px dark edge on the left and top; the neighbour's edge draws the other side.
  if (v_size.x > 3.0 && v_size.y > 3.0 && (v_local.x < 1.0 || v_local.y < 1.0)) {
    rgb *= 0.45;
  }
  out_color = vec4(rgb, 1.0);
}`;

export class Renderer {
  private gl: WebGL2RenderingContext;
  private rects: WebGLBuffer;
  private colors: WebGLBuffer;
  private program: WebGLProgram;
  private uniforms: Record<'scale' | 'device' | 'dpr' | 'shift', WebGLUniformLocation | null>;
  private frame: Frame | null = null;
  /** Branch hues per folder, for the current scan. */
  private palettes = new Map<number, Palette>();

  constructor(private canvas: HTMLCanvasElement) {
    const gl = canvas.getContext('webgl2', { antialias: false, alpha: false, preserveDrawingBuffer: true });
    if (!gl) throw new Error('WebGL2 is not available');
    this.gl = gl;
    this.program = link(gl, VERTEX, FRAGMENT);
    this.uniforms = {
      scale: gl.getUniformLocation(this.program, 'u_scale'),
      device: gl.getUniformLocation(this.program, 'u_device'),
      dpr: gl.getUniformLocation(this.program, 'u_dpr'),
      shift: gl.getUniformLocation(this.program, 'u_shift'),
    };
    const vao = gl.createVertexArray();
    gl.bindVertexArray(vao);

    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([0, 0, 1, 0, 0, 1, 1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

    this.rects = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, this.rects);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 4, gl.FLOAT, false, 0, 0);
    gl.vertexAttribDivisor(1, 1);

    this.colors = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, this.colors);
    gl.enableVertexAttribArray(2);
    gl.vertexAttribPointer(2, 4, gl.UNSIGNED_BYTE, true, 0, 0);
    gl.vertexAttribDivisor(2, 1);
  }

  /** Uploads a new frame's tiles; null draws nothing. */
  setFrame(frame: Frame | null) {
    const gl = this.gl;
    this.frame = frame;
    if (!frame) {
      this.palettes.clear();
      return;
    }
    let palette = this.palettes.get(frame.header.folder);
    if (!palette) this.palettes.set(frame.header.folder, (palette = new Palette()));
    gl.bindBuffer(gl.ARRAY_BUFFER, this.rects);
    gl.bufferData(gl.ARRAY_BUFFER, frame.rects, gl.DYNAMIC_DRAW);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.colors);
    gl.bufferData(gl.ARRAY_BUFFER, tileColors(frame, palette), gl.DYNAMIC_DRAW);
  }

  /**
   * Draws the current frame stretched to the canvas's CSS size. `time` (ms)
   * places the stripes on tiles still being scanned; pass 0 to hold them still.
   */
  draw(cssWidth: number, cssHeight: number, dpr: number, time = 0) {
    const gl = this.gl;
    gl.viewport(0, 0, this.canvas.width, this.canvas.height);
    gl.clearColor(0.086, 0.094, 0.11, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    const f = this.frame;
    if (!f || f.count === 0) return;
    gl.useProgram(this.program);
    gl.uniform2f(this.uniforms.scale, cssWidth / f.header.width, cssHeight / f.header.height);
    gl.uniform2f(this.uniforms.device, this.canvas.width, this.canvas.height);
    gl.uniform1f(this.uniforms.dpr, dpr);
    gl.uniform1f(this.uniforms.shift, ((time / 1000) * STRIPE_SPEED) % STRIPE_PERIOD);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, f.count);
  }
}

function link(gl: WebGL2RenderingContext, vs: string, fs: string): WebGLProgram {
  const program = gl.createProgram();
  for (const [type, source] of [
    [gl.VERTEX_SHADER, vs],
    [gl.FRAGMENT_SHADER, fs],
  ] as const) {
    const shader = gl.createShader(type)!;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
      throw new Error(`shader: ${gl.getShaderInfoLog(shader)}`);
    }
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error(`program: ${gl.getProgramInfoLog(program)}`);
  }
  return program;
}

/**
 * Hue spacing, in degrees, among the largest `HUE_NEIGHBOURS` branches: a new
 * hue aims for `HUE_GAP` from theirs, and a branch closer than `HUE_CLASH` to
 * a larger one gets a new hue. The gap between the two keeps that from flapping.
 */
const HUE_GAP = 30;
const HUE_CLASH = 20;
const HUE_NEIGHBOURS = 6;
const HUE_TRIES = 12;

/**
 * The hues of one folder's branches (its direct children). A branch keeps
 * its hue, so colours stay put while a scan changes sizes, order and
 * positions every frame, and when going back up to the folder.
 */
export class Palette {
  private hues = new Map<number, number>();
  /** Branches that already changed hue once. */
  private moved = new Set<number>();
  private step = 0;

  /**
   * Sets `hue` for the frame's top-level tiles (the first `topCount`, largest
   * first). New branches take golden-angle steps, skipping steps that land
   * near one of the largest branches' hues. Hues are handed out as branches
   * first appear, when their final size is unknown, so a branch that grows
   * into the largest few next to a similar hue is moved away from it, once.
   */
  assign(f: Frame, hue: Float32Array) {
    const top = f.topCount;
    const near = Math.min(top, HUE_NEIGHBOURS);
    for (let i = 0; i < top; i++) hue[i] = this.hues.get(f.node[i]) ?? NaN;
    for (let i = 1; i < near; i++) {
      if (hueGap(hue[i], hue, i) < HUE_CLASH && !this.moved.has(f.node[i])) {
        this.moved.add(f.node[i]);
        hue[i] = NaN;
      }
    }
    for (let i = 0; i < top; i++) {
      if (!Number.isNaN(hue[i])) continue;
      let [best, bestGap] = [0, -1];
      for (let k = 0; k < HUE_TRIES && bestGap < HUE_GAP; k++) {
        const gap = hueGap(stepHue(this.step + k), hue, near);
        if (gap > bestGap) [best, bestGap] = [k, gap];
      }
      hue[i] = stepHue(this.step + best);
      this.step += best + 1;
      this.hues.set(f.node[i], hue[i]);
    }
  }
}

const stepHue = (step: number) => (step * 137.508 + 205) % 360;

/** Degrees from hue `h` to the nearest of `hues[0..n]` that is set (not NaN); 180 if none. */
function hueGap(h: number, hues: Float32Array, n: number): number {
  let gap = 180;
  for (let j = 0; j < n; j++) {
    const d = Math.abs(h - hues[j]);
    if (d >= 0) gap = Math.min(gap, d > 180 ? 360 - d : d); // false for NaN
  }
  return gap;
}

/**
 * RGBA8 per tile. Each branch (a direct child of the view folder) gets its
 * own hue from `palette`, so it stays recognisable at any depth. Files are
 * bright cushions, folders darker flat frames, merged small items a muted stripe.
 */
export function tileColors(f: Frame, palette = new Palette()): Uint8Array {
  const out = new Uint8Array(4 * f.count);
  const hue = new Float32Array(f.count);
  palette.assign(f, hue);
  for (let i = 0; i < f.count; i++) {
    const p = f.parent[i];
    if (p !== NO_PARENT) hue[i] = hue[p];
    const depth = f.depth(i);
    const kind = f.kind(i);
    let s: number, l: number, style: number;
    if (kind === Kind.Dir) {
      [s, l, style] = [0.28, Math.max(0.2, 0.36 - 0.03 * depth), 2];
      if (f.flags(i) & FLAG_READ_ERROR) s = 0.05;
    } else if (kind === Kind.Rest) {
      [s, l, style] = [0.18, 0.5, 4];
    } else if (kind === Kind.File) {
      [s, l, style] = [0.62, Math.min(0.66, 0.54 + 0.03 * depth), 0];
    } else {
      [s, l, style] = [0, 0.55, 0];
    }
    if (style && f.flags(i) & FLAG_SCANNING) style++;
    hsl(hue[i], s, l, out, 4 * i);
    out[4 * i + 3] = style;
  }
  return out;
}

export function hsl(h: number, s: number, l: number, out: Uint8Array, o: number) {
  const a = s * Math.min(l, 1 - l);
  const channel = (n: number) => {
    const k = (n + h / 30) % 12;
    return 255 * (l - a * Math.max(-1, Math.min(k - 3, 9 - k, 1)));
  };
  out[o] = channel(0);
  out[o + 1] = channel(8);
  out[o + 2] = channel(4);
}
