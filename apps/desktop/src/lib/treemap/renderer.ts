// Draws a frame's tiles with WebGL2: one instanced draw call, whatever the
// tile count. Rects go to the GPU straight from the frame's Float32Array.

import { FLAG_READ_ERROR, type Frame, Kind, NO_PARENT } from '../ipc';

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
out vec4 out_color;

// v_color.a: 0 file (cushion), 1/3 folder (flat), 2/3 merged small items (striped)
void main() {
  vec3 rgb = v_color.rgb;
  if (v_color.a < 0.1) {
    vec2 c = v_local / v_size * 2.0 - 1.0;
    vec3 n = normalize(vec3(c * 0.8, 1.0));
    float light = dot(n, normalize(vec3(-0.45, -0.65, 1.0)));
    rgb *= 0.28 + 0.82 * light;
  } else if (v_color.a > 0.5) {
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
  private uniforms: Record<'scale' | 'device' | 'dpr', WebGLUniformLocation | null>;
  private frame: Frame | null = null;

  constructor(private canvas: HTMLCanvasElement) {
    const gl = canvas.getContext('webgl2', { antialias: false, alpha: false, preserveDrawingBuffer: true });
    if (!gl) throw new Error('WebGL2 is not available');
    this.gl = gl;
    this.program = link(gl, VERTEX, FRAGMENT);
    this.uniforms = {
      scale: gl.getUniformLocation(this.program, 'u_scale'),
      device: gl.getUniformLocation(this.program, 'u_device'),
      dpr: gl.getUniformLocation(this.program, 'u_dpr'),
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

  /** Uploads a new frame's tiles. */
  setFrame(frame: Frame) {
    const gl = this.gl;
    this.frame = frame;
    gl.bindBuffer(gl.ARRAY_BUFFER, this.rects);
    gl.bufferData(gl.ARRAY_BUFFER, frame.rects, gl.DYNAMIC_DRAW);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.colors);
    gl.bufferData(gl.ARRAY_BUFFER, tileColors(frame), gl.DYNAMIC_DRAW);
  }

  /** Draws the current frame stretched to the canvas's CSS size. */
  draw(cssWidth: number, cssHeight: number, dpr: number) {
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
 * RGBA8 per tile. Each branch (a direct child of the view folder) gets its
 * own hue, so it stays recognisable at any depth. Files are bright cushions,
 * folders darker flat frames, merged small items a muted stripe.
 */
export function tileColors(f: Frame): Uint8Array {
  const out = new Uint8Array(4 * f.count);
  const hue = new Float32Array(f.count);
  for (let i = 0; i < f.count; i++) {
    const p = f.parent[i];
    hue[i] = p === NO_PARENT ? (i * 137.508 + 205) % 360 : hue[p];
    const depth = f.depth(i);
    const kind = f.kind(i);
    let s: number, l: number, style: number;
    if (kind === Kind.Dir) {
      [s, l, style] = [0.28, Math.max(0.2, 0.36 - 0.03 * depth), 85];
      if (f.flags(i) & FLAG_READ_ERROR) s = 0.05;
    } else if (kind === Kind.Rest) {
      [s, l, style] = [0.18, 0.5, 170];
    } else if (kind === Kind.File) {
      [s, l, style] = [0.62, Math.min(0.66, 0.54 + 0.03 * depth), 0];
    } else {
      [s, l, style] = [0, 0.55, 0];
    }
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
