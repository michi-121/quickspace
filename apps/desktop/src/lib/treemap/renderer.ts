// Draws a frame's tiles with WebGL2: one instanced draw call, whatever the
// tile count. Rects go to the GPU straight from the frame's Float32Array.

import { FLAG_READ_ERROR, FLAG_SCANNING, type Frame, Kind, NO_PARENT } from '../ipc';

/** Stripes on tiles still being scanned: period in CSS px, and drift in CSS px per second. */
const STRIPE_PERIOD = 14;
export const STRIPE_SPEED = 12;

/**
 * The part of the zoomed map the canvas shows, in CSS px: `w` by `h` is the
 * whole map at the current zoom (the size its layout was requested for), and
 * `x`, `y` is the scrolled-to corner. At zoom 1 it is the canvas itself.
 */
export interface Viewport {
  x: number;
  y: number;
  w: number;
  h: number;
}

/**
 * Highest magnification. Zooming re-lays the folder out this much larger, so
 * files too small to draw at 1x become tiles of their own rather than growing
 * blurry; the cap keeps that layout (and its tile count) affordable.
 */
export const MAX_ZOOM = 8;

const VERTEX = `#version 300 es
layout(location = 0) in vec2 a_corner;
layout(location = 1) in vec4 a_rect;
layout(location = 2) in vec4 a_color;
uniform vec2 u_scale;   // CSS px of the canvas per CSS px of the frame
uniform vec2 u_pan;     // top-left of the viewport within the frame, in canvas CSS px
uniform vec2 u_device;  // canvas size in device px
uniform float u_dpr;
out vec2 v_local;
out vec2 v_size;
out vec4 v_color;

void main() {
  // Snap edges to device pixels so neighbours meet without seams.
  vec2 p0 = floor((a_rect.xy * u_scale - u_pan) * u_dpr + 0.5);
  vec2 p1 = floor(((a_rect.xy + a_rect.zw) * u_scale - u_pan) * u_dpr + 0.5);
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
  private uniforms: Record<'scale' | 'pan' | 'device' | 'dpr' | 'shift', WebGLUniformLocation | null>;
  private frame: Frame | null = null;
  private mode: ColorMode = 'branch';
  /** Branch hues per folder, for the current scan. */
  private palettes = new Map<number, Palette>();

  constructor(private canvas: HTMLCanvasElement) {
    const gl = canvas.getContext('webgl2', { antialias: false, alpha: false, preserveDrawingBuffer: true });
    if (!gl) throw new Error('WebGL2 is not available');
    this.gl = gl;
    this.program = link(gl, VERTEX, FRAGMENT);
    this.uniforms = {
      scale: gl.getUniformLocation(this.program, 'u_scale'),
      pan: gl.getUniformLocation(this.program, 'u_pan'),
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

  /**
   * Uploads the tiles to draw; null draws nothing. Rects go up only when the
   * frame itself changed, so switching colour mode costs one colour upload.
   */
  setFrame(frame: Frame | null, mode: ColorMode = this.mode) {
    const gl = this.gl;
    const sameFrame = frame === this.frame;
    if (sameFrame && mode === this.mode) return;
    [this.frame, this.mode] = [frame, mode];
    if (!frame) {
      this.palettes.clear();
      return;
    }
    if (!sameFrame) {
      gl.bindBuffer(gl.ARRAY_BUFFER, this.rects);
      gl.bufferData(gl.ARRAY_BUFFER, frame.rects, gl.DYNAMIC_DRAW);
    }
    let palette = this.palettes.get(frame.header.folder);
    if (!palette) this.palettes.set(frame.header.folder, (palette = new Palette()));
    gl.bindBuffer(gl.ARRAY_BUFFER, this.colors);
    gl.bufferData(gl.ARRAY_BUFFER, tileColors(frame, palette, mode), gl.DYNAMIC_DRAW);
  }

  /**
   * Draws the current frame into a `cssWidth` by `cssHeight` canvas. The frame
   * is stretched to `map` (the map's full size at the current zoom, which the
   * frame was laid out for unless one is still in flight) and shifted so that
   * `map.x`, `map.y` sits at the canvas's top left. `time` (ms) places the
   * stripes on tiles still being scanned; pass 0 to hold them still.
   */
  draw(dpr: number, map: Viewport, time = 0) {
    const gl = this.gl;
    gl.viewport(0, 0, this.canvas.width, this.canvas.height);
    gl.clearColor(0.086, 0.094, 0.11, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    const f = this.frame;
    if (!f || f.count === 0) return;
    gl.useProgram(this.program);
    gl.uniform2f(this.uniforms.scale, map.w / f.header.width, map.h / f.header.height);
    gl.uniform2f(this.uniforms.pan, map.x, map.y);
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

/** How tiles are coloured. The layout is the same in all three. */
export type ColorMode = 'branch' | 'size' | 'type';

export const COLOR_MODES: { id: ColorMode; label: string; hint: string }[] = [
  { id: 'branch', label: 'By folder', hint: 'A hue per top-level folder, kept as you drill in.' },
  { id: 'size', label: 'By size', hint: 'Dark for small files, bright for large ones, on a log scale.' },
  { id: 'type', label: 'By file type', hint: 'A colour per kind of file, from its extension.' },
];

/**
 * Anchors of the size ramp, small to large. Lightness rises the whole way, so
 * the scale still reads as an order in greyscale or to a colourblind eye;
 * the hue shift just makes neighbouring decades easier to tell apart.
 */
const SIZE_RAMP: [number, number, number][] = [
  [30, 22, 68],
  [92, 32, 116],
  [164, 50, 106],
  [222, 92, 74],
  [246, 156, 58],
  [250, 220, 142],
];
/** The ramp spans 4 KiB to 4 GiB; anything outside clamps to an end. Fixed
 *  rather than fitted to the view, so a file keeps its colour as you navigate. */
const SIZE_MIN_LOG2 = 12;
const SIZE_MAX_LOG2 = 32;

/** Position of `size` on the ramp, 0 to 1. */
export function sizeRank(size: number): number {
  if (!(size > 0)) return 0;
  const t = (Math.log2(size) - SIZE_MIN_LOG2) / (SIZE_MAX_LOG2 - SIZE_MIN_LOG2);
  return Math.min(1, Math.max(0, t));
}

/** The ramp colour at `t` (0 to 1), interpolated between anchors. */
export function sizeColor(t: number): [number, number, number] {
  const x = Math.min(1, Math.max(0, t)) * (SIZE_RAMP.length - 1);
  const i = Math.min(SIZE_RAMP.length - 2, Math.floor(x));
  const k = x - i;
  const [a, b] = [SIZE_RAMP[i], SIZE_RAMP[i + 1]];
  return [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k];
}

export interface Category {
  id: string;
  label: string;
  /** Hue and saturation; files and folders differ only in lightness. */
  h: number;
  s: number;
}

/** The last entry is the fallback and must stay last; `categoryOf` returns its index. */
export const CATEGORIES: Category[] = [
  { id: 'video', label: 'Video', h: 278, s: 0.5 },
  { id: 'image', label: 'Images', h: 322, s: 0.52 },
  { id: 'audio', label: 'Audio', h: 192, s: 0.55 },
  { id: 'archive', label: 'Archives', h: 42, s: 0.62 },
  { id: 'disk', label: 'Disk & VM images', h: 20, s: 0.6 },
  { id: 'document', label: 'Documents', h: 214, s: 0.55 },
  { id: 'code', label: 'Code & text', h: 128, s: 0.46 },
  { id: 'data', label: 'Data & databases', h: 180, s: 0.5 },
  { id: 'binary', label: 'Programs & libraries', h: 2, s: 0.5 },
  { id: 'font', label: 'Fonts', h: 96, s: 0.4 },
  { id: 'temp', label: 'Logs, cache & temp', h: 30, s: 0.14 },
  { id: 'other', label: 'Other', h: 0, s: 0 },
];

const OTHER = CATEGORIES.length - 1;

/** Extension (no dot, lower case) to a [`CATEGORIES`] id. */
const EXTENSIONS: Record<string, string> = {
  // Video
  mp4: 'video', mkv: 'video', avi: 'video', mov: 'video', wmv: 'video', flv: 'video',
  webm: 'video', m4v: 'video', mpg: 'video', mpeg: 'video', m2ts: 'video',
  vob: 'video', rmvb: 'video', '3gp': 'video', ogv: 'video',
  // Images
  jpg: 'image', jpeg: 'image', png: 'image', gif: 'image', bmp: 'image', tif: 'image',
  tiff: 'image', webp: 'image', heic: 'image', heif: 'image', svg: 'image', ico: 'image',
  raw: 'image', cr2: 'image', nef: 'image', arw: 'image', dng: 'image', psd: 'image',
  xcf: 'image', ai: 'image', eps: 'image', avif: 'image',
  // Audio
  mp3: 'audio', wav: 'audio', flac: 'audio', aac: 'audio', ogg: 'audio', m4a: 'audio',
  wma: 'audio', opus: 'audio', aiff: 'audio', alac: 'audio', mid: 'audio', midi: 'audio',
  // Archives
  zip: 'archive', rar: 'archive', '7z': 'archive', tar: 'archive', gz: 'archive',
  bz2: 'archive', xz: 'archive', zst: 'archive', lz4: 'archive', cab: 'archive',
  tgz: 'archive', jar: 'archive', war: 'archive', pkg: 'archive', deb: 'archive',
  rpm: 'archive', apk: 'archive', nupkg: 'archive', whl: 'archive', crx: 'archive',
  // Disk and VM images
  iso: 'disk', img: 'disk', vhd: 'disk', vhdx: 'disk', vmdk: 'disk', vdi: 'disk',
  qcow2: 'disk', dmg: 'disk', wim: 'disk', esd: 'disk', vmem: 'disk',
  // Documents
  pdf: 'document', doc: 'document', docx: 'document', xls: 'document', xlsx: 'document',
  ppt: 'document', pptx: 'document', odt: 'document', ods: 'document', odp: 'document',
  rtf: 'document', epub: 'document', mobi: 'document', azw3: 'document', djvu: 'document',
  pages: 'document', numbers: 'document', key: 'document', one: 'document',
  // Code and text
  txt: 'code', md: 'code', rs: 'code', c: 'code', h: 'code', cpp: 'code', hpp: 'code',
  cc: 'code', cs: 'code', java: 'code', kt: 'code', swift: 'code', go: 'code', py: 'code',
  rb: 'code', php: 'code', js: 'code', mjs: 'code', cjs: 'code', jsx: 'code', ts: 'code',
  tsx: 'code', svelte: 'code', vue: 'code', html: 'code', htm: 'code', css: 'code',
  scss: 'code', less: 'code', sh: 'code', bash: 'code', zsh: 'code', ps1: 'code',
  bat: 'code', cmd: 'code', lua: 'code', pl: 'code', r: 'code', scala: 'code',
  sql: 'code', patch: 'code', diff: 'code', tex: 'code',
  // Data and databases
  json: 'data', xml: 'data', yaml: 'data', yml: 'data', toml: 'data', ini: 'data',
  cfg: 'data', conf: 'data', csv: 'data', tsv: 'data', parquet: 'data', avro: 'data',
  db: 'data', sqlite: 'data', sqlite3: 'data', mdb: 'data', accdb: 'data', pdb: 'data',
  dat: 'data', pak: 'data', bak: 'data', idx: 'data', pack: 'data',
  // `.bin` is far more often a build artefact or blob than a disk image.
  bin: 'data', rmeta: 'data',
  // Programs and libraries
  exe: 'binary', dll: 'binary', so: 'binary', dylib: 'binary', sys: 'binary',
  msi: 'binary', o: 'binary', obj: 'binary', lib: 'binary', a: 'binary', pyd: 'binary',
  node: 'binary', wasm: 'binary', rlib: 'binary', app: 'binary', msix: 'binary',
  // Fonts
  ttf: 'font', otf: 'font', woff: 'font', woff2: 'font', eot: 'font', fon: 'font',
  // Logs, cache and temp
  log: 'temp', tmp: 'temp', temp: 'temp', cache: 'temp', dmp: 'temp', etl: 'temp',
  crdownload: 'temp', part: 'temp', swp: 'temp', old: 'temp', chk: 'temp', evtx: 'temp',
};

const BY_EXTENSION = new Map<string, number>(
  Object.entries(EXTENSIONS).map(([ext, id]) => [ext, CATEGORIES.findIndex((c) => c.id === id)]),
);

/** Index into [`CATEGORIES`] for a file name; the fallback for no or unknown extension. */
export function categoryOf(name: string): number {
  const dot = name.lastIndexOf('.');
  if (dot <= 0 || dot === name.length - 1) return OTHER;
  const ext = name.slice(dot + 1).toLowerCase();
  // Long tails like `.backup-2024-01-02` are names, not extensions.
  if (ext.length > 8) return OTHER;
  return BY_EXTENSION.get(ext) ?? OTHER;
}

/** Bytes per category among the frame's file tiles, largest first; empty ones dropped. */
export function categoryTotals(f: Frame): { category: Category; bytes: number }[] {
  const totals = new Float64Array(CATEGORIES.length);
  for (let i = 0; i < f.count; i++) {
    if (f.kind(i) === Kind.File) totals[categoryOf(f.name(i))] += f.size[i];
  }
  return CATEGORIES.map((category, i) => ({ category, bytes: totals[i] }))
    .filter((e) => e.bytes > 0)
    .sort((a, b) => b.bytes - a.bytes);
}

/**
 * RGBA8 per tile, for the given colour mode. `branch` gives each branch (a
 * direct child of the view folder) its own hue from `palette`, so it stays
 * recognisable at any depth; `size` and `type` colour every tile on its own.
 * Files are bright cushions, folders darker flat frames, merged small items a
 * muted stripe, whatever the mode.
 */
export function tileColors(f: Frame, palette = new Palette(), mode: ColorMode = 'branch'): Uint8Array {
  const out = new Uint8Array(4 * f.count);
  const hue = new Float32Array(f.count);
  // Assigned in every mode, so branch hues don't shift when the mode is toggled.
  palette.assign(f, hue);
  for (let i = 0; i < f.count; i++) {
    const p = f.parent[i];
    if (p !== NO_PARENT) hue[i] = hue[p];
    const depth = f.depth(i);
    const kind = f.kind(i);
    const o = 4 * i;
    let style: number;
    if (kind === Kind.Rest) {
      // Merged tiles hold a mix of sizes and types, so they stay neutral.
      style = 4;
      hsl(mode === 'branch' ? hue[i] : 0, mode === 'branch' ? 0.18 : 0, 0.5, out, o);
    } else if (kind === Kind.Dir) {
      style = 2;
      if (mode === 'size') {
        // Folders sit a step darker than a file of the same size, so the
        // nesting stays readable against their contents.
        const [r, g, b] = sizeColor(sizeRank(f.size[i]));
        [out[o], out[o + 1], out[o + 2]] = [r * 0.52, g * 0.52, b * 0.52];
      } else if (mode === 'type') {
        hsl(0, 0, Math.max(0.16, 0.3 - 0.025 * depth), out, o);
      } else {
        const s = f.flags(i) & FLAG_READ_ERROR ? 0.05 : 0.28;
        hsl(hue[i], s, Math.max(0.2, 0.36 - 0.03 * depth), out, o);
      }
    } else if (mode === 'size') {
      style = 0;
      const [r, g, b] = sizeColor(sizeRank(f.size[i]));
      [out[o], out[o + 1], out[o + 2]] = [r, g, b];
    } else if (mode === 'type') {
      style = 0;
      const c = CATEGORIES[kind === Kind.File ? categoryOf(f.name(i)) : OTHER];
      hsl(c.h, c.s, 0.58, out, o);
    } else if (kind === Kind.File) {
      style = 0;
      hsl(hue[i], 0.62, Math.min(0.66, 0.54 + 0.03 * depth), out, o);
    } else {
      style = 0;
      hsl(hue[i], 0, 0.55, out, o);
    }
    if (style && f.flags(i) & FLAG_SCANNING) style++;
    out[o + 3] = style;
  }
  return out;
}

/** A category's swatch colour, for the legend. */
export function categoryCss(c: Category): string {
  return `hsl(${c.h} ${Math.round(c.s * 100)}% 58%)`;
}

/** The size ramp as a CSS gradient, for the legend. */
export function sizeRampCss(): string {
  const stops = SIZE_RAMP.map((c, i) => `rgb(${c.join(' ')}) ${((100 * i) / (SIZE_RAMP.length - 1)).toFixed(0)}%`);
  return `linear-gradient(90deg, ${stops.join(', ')})`;
}

/** Labels under the size ramp, evenly spaced along it. */
export const SIZE_RAMP_TICKS = [12, 17, 22, 27, 32].map((log2) => Math.pow(2, log2));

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
