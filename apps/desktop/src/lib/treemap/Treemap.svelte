<script lang="ts">
  import { onMount } from 'svelte';
  import { FLAG_READ_ERROR, FLAG_SCANNING, type Frame, Kind } from '../ipc';
  import { bytes, count } from '../format';
  import { Renderer, STRIPE_SPEED } from './renderer';

  interface Props {
    frame: Frame | null;
    /** A folder tile was clicked. */
    onopen: (folder: number) => void;
    /** Mouse back button. */
    onup: () => void;
    onresize: (width: number, height: number) => void;
    /** A frame reached the screen. */
    onpaint?: (frame: Frame) => void;
  }
  let { frame, onopen, onup, onresize, onpaint }: Props = $props();

  let host: HTMLDivElement;
  let canvas: HTMLCanvasElement;
  let labels: HTMLCanvasElement;
  let renderer: Renderer | null = null;
  let failure = $state('');

  // CSS size of the canvas; frames laid out for another size are stretched until the next one arrives.
  let width = 0;
  let height = 0;
  let dpr = 1;
  let uploaded: Frame | null = null;
  let timer = 0;
  const still = matchMedia('(prefers-reduced-motion: reduce)').matches;

  let pointer = $state<{ x: number; y: number } | null>(null);
  let hover = $derived(frame && pointer ? hitAt(frame, pointer.x, pointer.y) : -1);
  let target = $derived(frame && hover >= 0 ? frame.folderAt(hover) : -1);

  onMount(() => {
    try {
      renderer = new Renderer(canvas);
    } catch (e) {
      failure = String(e);
    }
    const observer = new ResizeObserver(() => {
      const r = host.getBoundingClientRect();
      [width, height, dpr] = [r.width, r.height, window.devicePixelRatio || 1];
      for (const c of [canvas, labels]) {
        c.width = Math.round(width * dpr);
        c.height = Math.round(height * dpr);
      }
      paint(frame);
      onresize(width, height);
    });
    observer.observe(host);
    return () => {
      observer.disconnect();
      clearTimeout(timer);
    };
  });

  $effect(() => paint(frame));

  function paint(f: Frame | null) {
    if (!renderer || !width) return;
    if (f !== uploaded) {
      renderer.setFrame(f);
      uploaded = f;
    }
    draw();
    paintLabels(f);
    if (f) requestAnimationFrame(() => onpaint?.(f));
  }

  /**
   * Draws the tiles. While the folder is still being scanned, draws again once
   * its stripes have drifted a device pixel, rather than at the display's rate.
   */
  function draw() {
    renderer!.draw(width, height, dpr, still ? 0 : performance.now());
    if (!still && !timer && uploaded && uploaded.header.flags & FLAG_SCANNING) {
      timer = setTimeout(
        () =>
          requestAnimationFrame(() => {
            timer = 0;
            draw();
          }),
        1000 / (STRIPE_SPEED * dpr),
      );
    }
  }

  function scaleOf(f: Frame) {
    return { sx: width / f.header.width, sy: height / f.header.height };
  }

  function hitAt(f: Frame, x: number, y: number) {
    const { sx, sy } = scaleOf(f);
    return f.hit(x / sx, y / sy);
  }

  function paintLabels(f: Frame | null) {
    const g = labels.getContext('2d')!;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.clearRect(0, 0, width, height);
    if (!f) return;
    const { sx, sy } = scaleOf(f);
    const r = f.rects;
    g.font = '11px "Segoe UI", system-ui, sans-serif';
    g.textBaseline = 'middle';
    for (let i = 0; i < f.count; i++) {
      const [x, y, w, h] = [r[4 * i] * sx, r[4 * i + 1] * sy, r[4 * i + 2] * sx, r[4 * i + 3] * sy];
      if (w < 40 || h < 14) continue;
      const kind = f.kind(i);
      if (kind === Kind.Dir && f.hasHeader(i)) {
        g.fillStyle = '#eef0f3e6';
        fillFitted(g, `${f.name(i)}  ${bytes(f.size[i])}`, x + 5, y + 8 * sy, w - 9);
      } else if (kind === Kind.Dir && f.childCount[i] > 0) {
        continue; // contents shown, no strip to write in
      } else {
        const text = kind === Kind.Rest ? `${count(f.items[i])} small items` : f.name(i);
        const two = h >= 32;
        g.fillStyle = kind === Kind.Dir ? '#eef0f3e6' : '#0b0d12d9';
        fillFitted(g, text, x + 5, y + (two ? 11 : h / 2), w - 9);
        if (two) fillFitted(g, bytes(f.size[i]), x + 5, y + 25, w - 9);
      }
    }
  }

  function fillFitted(g: CanvasRenderingContext2D, text: string, x: number, y: number, max: number) {
    let width = g.measureText(text).width;
    let keep = text.length;
    let fitted = text;
    // Characters vary in width, so shorten by the overshoot until it fits.
    while (width > max) {
      keep = Math.min(keep - 1, Math.floor((keep * max) / width));
      if (keep < 3) return;
      fitted = text.slice(0, keep - 1) + '…';
      width = g.measureText(fitted).width;
    }
    g.fillText(fitted, x, y);
  }

  function box(f: Frame, i: number) {
    const { sx, sy } = scaleOf(f);
    const r = f.rects;
    return `left:${r[4 * i] * sx}px;top:${r[4 * i + 1] * sy}px;width:${r[4 * i + 2] * sx}px;height:${r[4 * i + 3] * sy}px`;
  }

  function describe(f: Frame, i: number) {
    const kind = f.kind(i);
    const share = f.header.size ? (100 * f.size[i]) / f.header.size : 0;
    const view = f.header.crumbs.at(-1)?.[1] ?? '';
    const lines = [`${bytes(f.size[i])} on disk · ${share.toFixed(share < 1 ? 2 : 1)}% of ${view}`];
    if (kind === Kind.Dir) lines.push(`Folder · ${count(f.items[i])} items`);
    if (kind === Kind.Rest) lines.push(`${count(f.items[i])} items too small to draw one by one`);
    if (kind === Kind.Link) lines.push('Link or junction, not followed');
    if (f.flags(i) & FLAG_SCANNING) {
      lines.push(kind === Kind.Rest ? 'Some are still being scanned' : 'Still being scanned; size so far');
    }
    if (f.flags(i) & FLAG_READ_ERROR) lines.push("Some contents couldn't be read; size is a lower bound");
    return {
      name: kind === Kind.Rest ? `${count(f.items[i])} smaller items` : f.name(i),
      path: f.path(i),
      lines,
    };
  }

  function tipStyle(p: { x: number; y: number }) {
    const flipX = p.x > width - 340;
    const flipY = p.y > height - 110;
    return `left:${p.x}px;top:${p.y}px;transform:translate(${flipX ? 'calc(-100% - 14px)' : '14px'},${flipY ? 'calc(-100% - 12px)' : '18px'})`;
  }

  function move(e: PointerEvent) {
    const r = host.getBoundingClientRect();
    pointer = { x: e.clientX - r.left, y: e.clientY - r.top };
  }

  function click(e: MouseEvent) {
    if (e.button === 0 && frame && target >= 0) onopen(frame.node[target]);
  }

  function auxup(e: MouseEvent) {
    if (e.button === 3) {
      e.preventDefault();
      onup();
    }
  }
</script>

<div
  class="treemap"
  bind:this={host}
  onpointermove={move}
  onpointerleave={() => (pointer = null)}
  onclick={click}
  onmouseup={auxup}
  style:cursor={target >= 0 ? 'pointer' : 'default'}
  role="presentation"
>
  <canvas bind:this={canvas}></canvas>
  <canvas bind:this={labels}></canvas>
  {#if frame && hover >= 0 && pointer}
    {#if target >= 0}
      <div class="outline target" style={box(frame, target)}></div>
    {/if}
    {#if target !== hover}
      <div class="outline hover" style={box(frame, hover)}></div>
    {/if}
    {@const info = describe(frame, hover)}
    <div class="tip" style={tipStyle(pointer)}>
      <div class="name">{info.name}</div>
      <div class="path">{info.path}</div>
      {#each info.lines as line}
        <div>{line}</div>
      {/each}
    </div>
  {/if}
  {#if failure}
    <p class="failure">Can't draw the treemap: {failure}</p>
  {/if}
</div>

<style>
  .treemap {
    position: absolute;
    inset: 0;
    overflow: hidden;
    user-select: none;
  }
  canvas {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
  }
  .outline {
    position: absolute;
    pointer-events: none;
    box-sizing: border-box;
  }
  .target {
    border: 2px solid #fff;
    box-shadow:
      0 0 0 1px #000a,
      inset 0 0 0 1px #000a;
  }
  .hover {
    border: 1px solid #ffffffb0;
  }
  .tip {
    position: absolute;
    z-index: 2;
    pointer-events: none;
    max-width: 320px;
    padding: 7px 9px;
    border-radius: 6px;
    background: #0d0f13f2;
    border: 1px solid #ffffff1f;
    box-shadow: 0 6px 20px #0008;
    color: #c9ced6;
    font-size: 12px;
    line-height: 1.45;
    font-variant-numeric: tabular-nums;
  }
  .name {
    color: #fff;
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .path {
    color: #8d95a1;
    margin-bottom: 3px;
    overflow-wrap: anywhere;
  }
  .failure {
    position: absolute;
    inset: auto 16px 16px;
    color: #ff8d8d;
  }
</style>
