<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { FLAG_READ_ERROR, FLAG_SCANNING, type Frame, type Item, Kind, NO_PARENT } from '../ipc';
  import { bytes, count } from '../format';
  import { FONT, isDark, onThemeChange, rgb, token } from '../theme';
  import Icon from '../ui/Icon.svelte';
  import { type ColorMode, MAX_ZOOM, Renderer, STRIPE_SPEED, type Viewport, describeType, lightOnFolder } from './renderer';
  import {
    type Camera,
    type FocusRequest,
    between,
    centreOn,
    easeOut,
    glideMs,
    marginFor,
    planClick,
  } from './camera';

  interface Props {
    frame: Frame | null;
    /** How tiles are coloured. */
    mode?: ColorMode;
    /** What this desktop calls its file manager, for the context menu. */
    manager?: string;
    /** A folder tile was clicked. */
    onopen: (folder: number) => void;
    /** "Reveal" was chosen for an item; a merged tile gives its folder. */
    onreveal?: (node: number) => void;
    /** "Move to Recycle Bin" was chosen. The caller confirms before deleting. */
    ondelete?: (item: Item) => void;
    /** Mouse back button. */
    onup: () => void;
    /** The size to lay the folder out for: the viewport times the zoom, which comes as well. */
    onresize: (width: number, height: number, zoom: number) => void;
    /**
     * A folder was clicked and there's room to zoom onto it. Should resolve with
     * the frame laid out at the zoom that fits it (its `header.focus` says where
     * the folder is in it) once that frame is the one being shown, or with
     * null if that can't be worked out, in which case the zoom is a guess.
     */
    onfocus?: (request: FocusRequest) => Promise<Frame | null>;
    /** A frame reached the screen. */
    onpaint?: (frame: Frame) => void;
  }
  let {
    frame,
    mode = 'branch',
    manager = 'file manager',
    onopen,
    onreveal,
    ondelete,
    onup,
    onresize,
    onfocus,
    onpaint,
  }: Props = $props();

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

  /** Magnification. The folder is laid out for `viewport * zoom`, so zooming
   *  resolves small files into tiles of their own instead of enlarging them. */
  let zoom = $state(1);
  /** Scroll position within the zoomed map, in CSS px; always 0,0 at zoom 1. */
  let panX = $state(0);
  let panY = $state(0);
  let dragging = $state(false);
  /** Set while a pointer drag is panning, so the release isn't taken as a click. */
  let panned = false;

  export function zoomedIn() {
    return zoom > 1;
  }

  /** Bumped when the map is reset, so a zoom onto a folder that was waiting for its layout doesn't land in the new view. */
  let epoch = 0;

  /** Back to the whole folder at 1x. */
  export function resetZoom() {
    epoch++;
    setZoom(1);
  }

  /** Steps the zoom about the middle of the window, for the keyboard. */
  export function zoomBy(factor: number) {
    setZoom(zoom * factor);
  }

  /** Set from the click on a folder until its zoom has landed; further clicks wait. */
  let zooming = false;

  /**
   * A click on a folder tile: open it as a page if it already fills the window,
   * otherwise zoom onto it, the folder centred with a margin around it.
   *
   * Where the folder ends up can't be worked out here. A layout at another
   * zoom isn't the same picture larger (padding and name strips are fixed
   * pixels, and which files are too small to draw depends on the size), so a
   * camera aimed with the current frame lands somewhere else once the new
   * layout arrives. So the layout is fetched first, for the folder to be
   * measured in it, and only then does the camera glide there.
   */
  async function zoomInto(f: Frame, tile: number) {
    if (zooming) return;
    const { sx, sy } = scaleOf(f);
    const r = f.rects;
    const plan = planClick(r[4 * tile + 2] * sx, r[4 * tile + 3] * sy, zoom, width, height, MAX_ZOOM);
    if (!plan) return;
    const node = f.node[tile];
    if (plan.open) return onopen(node);

    zooming = true;
    const mine = epoch;
    try {
      const request: FocusRequest = {
        node,
        zoom: plan.guess,
        width,
        height,
        margin: marginFor(width, height),
        ancestors: ancestorsOf(f, tile),
      };
      const fitted = await onfocus?.(request);
      if (mine !== epoch) return;
      if (fitted?.header.focus) {
        // The new frame is already set; let it reach the renderer before the camera moves.
        await tick();
        await glideTo(fitted.header.focus);
      } else {
        guessZoom(f, tile, plan.guess);
      }
    } finally {
      zooming = false;
    }
  }

  /** The nodes of the folders around tile `i`, outermost last. */
  function ancestorsOf(f: Frame, i: number): number[] {
    const out: number[] = [];
    for (let t = f.parent[i]; t !== NO_PARENT; t = f.parent[t]) out.push(f.node[t]);
    return out;
  }

  /**
   * Zooms towards a tile by scaling the frame on screen, for when the exact
   * layout isn't available (the scan is still running). The tile ends up
   * roughly centred, and moves a little when the new layout arrives.
   */
  function guessZoom(f: Frame, i: number, next: number) {
    const { sx, sy } = scaleOf(f);
    const r = f.rects;
    const k = next / zoom;
    const cx = (r[4 * i] + r[4 * i + 2] / 2) * sx * k;
    const cy = (r[4 * i + 1] + r[4 * i + 3] / 2) * sy * k;
    stopGlide();
    setCamera(clamped({ zoom: next, x: cx - width / 2, y: cy - height / 2 }));
    onresize(width * zoom, height * zoom, zoom);
  }

  /** The animation frame of a glide under way, and what ends it early. */
  let gliding = 0;
  let endGlide: (() => void) | null = null;

  /** Stops a glide under way, leaving the camera where it is. */
  function stopGlide() {
    if (gliding) cancelAnimationFrame(gliding);
    gliding = 0;
    endGlide?.();
    endGlide = null;
  }

  /**
   * Moves the camera to where `focus` (a folder's tile in the frame on screen,
   * laid out for `focus.zoom`) is centred and, being at that zoom, needs no
   * new layout. Resolves when it arrives, or when something else takes over.
   */
  function glideTo(focus: { zoom: number; x: number; y: number; w: number; h: number }): Promise<void> {
    stopGlide();
    const from: Camera = { zoom, x: panX, y: panY };
    const to = clamped(centreOn(focus, focus.zoom, width, height));
    if (still) {
      setCamera(to);
      settle();
      return Promise.resolve();
    }
    const started = performance.now();
    const ms = glideMs(from, to);
    return new Promise((resolve) => {
      endGlide = resolve;
      // Writing the camera repaints: the paint effect reads zoom and pan.
      const step = (now: number) => {
        const t = Math.min(1, (now - started) / ms);
        setCamera(between(from, to, easeOut(t), width, height));
        if (t < 1) {
          gliding = requestAnimationFrame(step);
        } else {
          [gliding, endGlide] = [0, null];
          settle();
          resolve();
        }
      };
      gliding = requestAnimationFrame(step);
    });
  }

  /** After the camera lands: if the frame on screen isn't laid out for this zoom (the window was resized meanwhile), ask for one that is. */
  function settle() {
    if (frame && Math.abs(frame.header.width - width * zoom) > 1) onresize(width * zoom, height * zoom, zoom);
  }

  function setCamera(c: Camera) {
    [zoom, panX, panY] = [c.zoom, c.x, c.y];
  }

  /** Height of the caption strip above an exported image, in CSS px. */
  const CAPTION = 34;

  /**
   * The treemap exactly as it is on screen, as a PNG, with `title` and
   * `detail` captioned above it. Drawn at the display's pixel density, so the
   * image is as sharp as the window.
   */
  export async function toPng(title: string, detail: string): Promise<Blob> {
    const strip = Math.round(CAPTION * dpr);
    const out = document.createElement('canvas');
    [out.width, out.height] = [canvas.width, canvas.height + strip];
    const g = out.getContext('2d')!;
    g.fillStyle = token('--bg');
    g.fillRect(0, 0, out.width, out.height);
    // The GL buffer is kept (preserveDrawingBuffer), but redraw so that a
    // frame that arrived without a repaint can't be missed.
    draw();
    g.drawImage(canvas, 0, strip);
    g.drawImage(labels, 0, strip);

    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.textBaseline = 'middle';
    g.fillStyle = token('--muted');
    g.font = `11px ${FONT}`;
    const right = g.measureText(detail).width;
    g.fillText(detail, width - right - 12, CAPTION / 2);
    g.fillStyle = token('--text');
    g.font = `600 13px ${FONT}`;
    fillFitted(g, title, 12, CAPTION / 2, width - right - 36);
    g.fillStyle = token('--line');
    g.fillRect(0, CAPTION - 1, width, 1);

    return new Promise((resolve, reject) =>
      out.toBlob((b) => (b ? resolve(b) : reject(new Error('the image could not be encoded'))), 'image/png'),
    );
  }

  /**
   * Zooms to `next`, keeping the map point under `fx`, `fy` (canvas CSS px,
   * the centre by default) where it is, and asks for a layout at the new size.
   */
  function setZoom(next: number, fx = width / 2, fy = height / 2) {
    next = Math.min(MAX_ZOOM, Math.max(1, next));
    if (next === zoom) return;
    stopGlide();
    const k = next / zoom;
    [panX, panY] = [(panX + fx) * k - fx, (panY + fy) * k - fy];
    zoom = next;
    clampPan();
    onresize(width * zoom, height * zoom, zoom);
  }

  /** How far the window may run past the edge of a zoomed map, so a folder against the edge can still be centred. */
  const EDGE = 24;

  /** `c` moved back inside the map; at zoom 1 there is nowhere to scroll. */
  function clamped(c: Camera): Camera {
    const slack = c.zoom > 1 ? EDGE : 0;
    return {
      zoom: c.zoom,
      x: Math.min(Math.max(c.x, -slack), Math.max(0, width * (c.zoom - 1)) + slack),
      y: Math.min(Math.max(c.y, -slack), Math.max(0, height * (c.zoom - 1)) + slack),
    };
  }

  /** Keeps the scroll position inside the map. */
  function clampPan() {
    const c = clamped({ zoom, x: panX, y: panY });
    [panX, panY] = [c.x, c.y];
  }

  /** The part of the zoomed map on screen, for the renderer and the transforms. */
  function viewport(): Viewport {
    return { x: panX, y: panY, w: width * zoom, h: height * zoom };
  }

  let pointer = $state<{ x: number; y: number } | null>(null);
  let hover = $derived(frame && pointer ? hitAt(frame, pointer.x, pointer.y) : -1);
  let target = $derived(frame && hover >= 0 ? frame.folderAt(hover) : -1);

  onMount(() => {
    try {
      renderer = new Renderer(canvas);
    } catch (e) {
      failure = String(e);
    }
    const theme = () => {
      renderer?.setTheme(isDark(), rgb(token('--bg')));
      paint(frame);
    };
    theme();
    const unwatch = onThemeChange(theme);
    // Until the page's font is there, the labels are drawn in another one.
    document.fonts.load('11px "IBM Plex Sans"').then(() => paint(frame), () => {});
    const observer = new ResizeObserver(() => {
      const r = host.getBoundingClientRect();
      [width, height, dpr] = [r.width, r.height, window.devicePixelRatio || 1];
      for (const c of [canvas, labels]) {
        c.width = Math.round(width * dpr);
        c.height = Math.round(height * dpr);
      }
      clampPan();
      paint(frame);
      onresize(width * zoom, height * zoom, zoom);
    });
    observer.observe(host);
    // Not through `onwheel`: the zoom has to be able to cancel the default.
    host.addEventListener('wheel', wheel, { passive: false });
    return () => {
      observer.disconnect();
      unwatch();
      host.removeEventListener('wheel', wheel);
      clearTimeout(timer);
    };
  });

  // Reads both `frame` and `mode`, so either one repaints.
  $effect(() => paint(frame, mode));

  // A new frame renumbers the tiles, so a menu opened on the old one would
  // act on the wrong item. Navigating and every scan update land here.
  $effect(() => {
    frame;
    menu = null;
  });

  function paint(f: Frame | null, colors: ColorMode = mode) {
    if (!renderer || !width) return;
    renderer.setFrame(f, colors);
    uploaded = f;
    draw();
    paintLabels(f);
    if (f) requestAnimationFrame(() => onpaint?.(f));
  }

  /** Redraws the frame already uploaded, after a pan. */
  function redraw() {
    if (!renderer || !width) return;
    draw();
    paintLabels(frame);
  }

  /**
   * Draws the tiles. While the folder is still being scanned, draws again once
   * its stripes have drifted a device pixel, rather than at the display's rate.
   */
  function draw() {
    renderer!.draw(dpr, viewport(), still ? 0 : performance.now());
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

  /** Canvas CSS px per frame px. A frame laid out for an older zoom or size is
   *  stretched to the current one until its replacement arrives. */
  function scaleOf(f: Frame) {
    return { sx: (width * zoom) / f.header.width, sy: (height * zoom) / f.header.height };
  }

  function hitAt(f: Frame, x: number, y: number) {
    const { sx, sy } = scaleOf(f);
    return f.hit((x + panX) / sx, (y + panY) / sy);
  }

  function paintLabels(f: Frame | null) {
    const g = labels.getContext('2d')!;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.clearRect(0, 0, width, height);
    if (!f) return;
    const { sx, sy } = scaleOf(f);
    const r = f.rects;
    g.font = `11px ${FONT}`;
    g.textBaseline = 'middle';
    const dark = isDark();
    const onFolder = (i: number) => (lightOnFolder(f, i, mode, dark) ? '#f1efece6' : '#1f1d1be6');
    for (let i = 0; i < f.count; i++) {
      const [x, y, w, h] = [r[4 * i] * sx - panX, r[4 * i + 1] * sy - panY, r[4 * i + 2] * sx, r[4 * i + 3] * sy];
      if (w < 40 || h < 14) continue;
      if (x > width || y > height || x + w < 0 || y + h < 0) continue; // off screen when zoomed in
      const kind = f.kind(i);
      if (kind === Kind.Dir && f.hasHeader(i)) {
        g.fillStyle = onFolder(i);
        fillFitted(g, `${f.name(i)}  ${bytes(f.size[i])}`, x + 5, y + 8 * sy, w - 9);
      } else if (kind === Kind.Dir && f.childCount[i] > 0) {
        continue; // contents shown, no strip to write in
      } else {
        const text = kind === Kind.Rest ? `${count(f.items[i])} small items` : f.name(i);
        const two = h >= 32;
        g.fillStyle = kind === Kind.Dir ? onFolder(i) : '#12100fd9';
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
    return `left:${r[4 * i] * sx - panX}px;top:${r[4 * i + 1] * sy - panY}px;width:${r[4 * i + 2] * sx}px;height:${r[4 * i + 3] * sy}px`;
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
    if (mode === 'type') {
      const type = describeType(f, i);
      if (type) lines.push(type);
    }
    return {
      name: kind === Kind.Rest ? `${count(f.items[i])} smaller items` : f.name(i),
      path: f.path(i),
      lines,
    };
  }

  /** Everything a menu action needs about a tile, captured before the next
   *  frame renumbers the tiles. */
  function itemAt(i: number): Item {
    const f = frame!;
    return {
      node: f.node[i],
      name: f.name(i),
      path: f.path(i),
      kind: f.kind(i),
      size: f.size[i],
      items: f.items[i],
    };
  }

  function menuStyle(m: { x: number; y: number }) {
    const flipX = m.x > width - 230;
    const flipY = m.y > height - 130;
    return `left:${m.x}px;top:${m.y}px;transform:translate(${flipX ? '-100%' : '0'},${flipY ? '-100%' : '0'})`;
  }

  function tipStyle(p: { x: number; y: number }) {
    const flipX = p.x > width - 340;
    const flipY = p.y > height - 110;
    return `left:${p.x}px;top:${p.y}px;transform:translate(${flipX ? 'calc(-100% - 14px)' : '14px'},${flipY ? 'calc(-100% - 12px)' : '18px'})`;
  }

  /** The open context menu: where it sits, and the tile it acts on. */
  let menu = $state.raw<{ x: number; y: number; tile: number } | null>(null);

  /**
   * Whether the event landed on the tiles rather than on something drawn over
   * them (the zoom controls, the menu). Those are children of the host, so
   * without this a click on a control would also open the tile behind it.
   */
  function onMap(e: Event) {
    return e.target === canvas || e.target === labels || e.target === host;
  }

  function openMenu(e: MouseEvent) {
    e.preventDefault();
    if (!onMap(e)) return;
    const r = host.getBoundingClientRect();
    const [x, y] = [e.clientX - r.left, e.clientY - r.top];
    const tile = frame ? hitAt(frame, x, y) : -1;
    menu = tile >= 0 ? { x, y, tile } : null;
  }

  /** Runs `act` on the menu's tile, then closes the menu. The click stops
   *  here: the menu sits over the tiles, and must not also open one.
   *  `act` gets the tile as well as its node, because the menu (and anything
   *  the template derived from it) is gone by the time `act` runs. */
  function choose(e: MouseEvent, act: (node: number, tile: number) => void) {
    e.stopPropagation();
    const m = menu;
    menu = null;
    if (m && frame) act(frame.node[m.tile], m.tile);
  }

  /** Where the pointer was at the last pan step, in client px. */
  let dragFrom: { x: number; y: number } | null = null;

  function down(e: PointerEvent) {
    if (!onMap(e)) return;
    // At 1x the whole map is on screen, so a left press is only ever a click.
    if (e.button !== 0 || zoom === 1) return;
    stopGlide();
    dragFrom = { x: e.clientX, y: e.clientY };
    panned = false;
    host.setPointerCapture(e.pointerId);
  }

  function move(e: PointerEvent) {
    // No tile tooltip while the pointer is over the controls drawn on the map.
    // A drag captures the pointer to the host, so panning still reads as on-map.
    if (!onMap(e)) {
      pointer = null;
      return;
    }
    const r = host.getBoundingClientRect();
    pointer = { x: e.clientX - r.left, y: e.clientY - r.top };
    if (!dragFrom) return;
    const [dx, dy] = [e.clientX - dragFrom.x, e.clientY - dragFrom.y];
    // A hand that shifts a pixel or two while clicking isn't a drag.
    if (!panned && Math.abs(dx) + Math.abs(dy) < 3) return;
    [panned, dragging, dragFrom] = [true, true, { x: e.clientX, y: e.clientY }];
    [panX, panY] = [panX - dx, panY - dy];
    clampPan();
    redraw();
  }

  function up(e: PointerEvent) {
    if (!dragFrom) return;
    host.releasePointerCapture(e.pointerId);
    [dragFrom, dragging] = [null, false];
  }

  function wheel(e: WheelEvent) {
    e.preventDefault();
    const r = host.getBoundingClientRect();
    // Lines (deltaMode 1) are worth far more than pixels.
    const factor = Math.exp(-e.deltaY * (e.deltaMode === 1 ? 0.06 : 0.002));
    setZoom(zoom * factor, e.clientX - r.left, e.clientY - r.top);
  }

  function click(e: MouseEvent) {
    if (panned) {
      panned = false; // the press ended a pan, so it doesn't also open a folder
      return;
    }
    if (menu) {
      menu = null; // a click anywhere else dismisses the menu, and does nothing more
      return;
    }
    if (!onMap(e)) return; // the zoom controls have already handled it
    if (e.button === 0 && frame && target >= 0) zoomInto(frame, target);
  }

  function auxup(e: MouseEvent) {
    if (e.button === 3) {
      e.preventDefault();
      onup();
    }
  }
</script>

<svelte:window
  onkeydown={(e) => {
    if (e.key === 'Escape' && menu) menu = null;
  }}
/>

<div
  class="treemap"
  bind:this={host}
  onpointerdown={down}
  onpointermove={move}
  onpointerup={up}
  onpointercancel={up}
  onpointerleave={() => (pointer = null)}
  onclick={click}
  oncontextmenu={openMenu}
  onmouseup={auxup}
  style:cursor={dragging ? 'grabbing' : target >= 0 ? 'pointer' : zoom > 1 ? 'grab' : 'default'}
  role="presentation"
>
  <canvas bind:this={canvas}></canvas>
  <canvas bind:this={labels}></canvas>

  {#if frame && frame.count > 0}
    <div class="zoom float" role="group" aria-label="Zoom">
      <button onclick={() => setZoom(zoom / 1.6)} disabled={zoom <= 1} title="Zoom out (−)" aria-label="Zoom out"><Icon name="minus" size={14} /></button>
      <span class="level" title="Files too small to draw are merged; zooming in lays them out separately."
        >{Math.round(zoom * 100)}%</span
      >
      <button
        onclick={() => setZoom(zoom * 1.6)}
        disabled={zoom >= MAX_ZOOM}
        title="Zoom in (+)"
        aria-label="Zoom in"><Icon name="plus" size={14} /></button
      >
      <button onclick={resetZoom} disabled={zoom === 1} title="Fit the folder in the window (0)">Fit</button>
    </div>
  {/if}

  {#if menu && frame}
    {@const info = describe(frame, menu.tile)}
    <div class="menu float" style={menuStyle(menu)} role="menu">
      <div class="head">
        <div class="name">{info.name}</div>
        <div class="path">{info.path}</div>
      </div>
      {#if frame.kind(menu.tile) === Kind.Dir}
        <button role="menuitem" onclick={(e) => choose(e, onopen)}>Open</button>
      {/if}
      <button role="menuitem" onclick={(e) => choose(e, (n) => onreveal?.(n))}>
        {frame.kind(menu.tile) === Kind.Rest ? `Show the folder in ${manager}` : `Reveal in ${manager}`}
      </button>
      <!-- Not offered for a merged tile: its node is the folder holding the
           items, so deleting it would take far more than the tile stands for. -->
      {#if frame.kind(menu.tile) !== Kind.Rest}
        <button class="danger" role="menuitem" onclick={(e) => choose(e, (_, tile) => ondelete?.(itemAt(tile)))}>
          Move to Recycle Bin…
        </button>
      {/if}
    </div>
  {/if}

  {#if frame && hover >= 0 && pointer && !dragging && !menu}
    {#if target >= 0}
      <div class="outline target" style={box(frame, target)}></div>
    {/if}
    {#if target !== hover}
      <div class="outline hover" style={box(frame, hover)}></div>
    {/if}
    {@const info = describe(frame, hover)}
    <div class="tip float" style={tipStyle(pointer)}>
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
  .zoom {
    position: absolute;
    right: 12px;
    bottom: 12px;
    /* Above the tooltip and the menu: a control you can see but not reach,
       because a tooltip for the tile behind it is in the way, is worse than
       a tooltip that gets clipped. */
    z-index: 4;
    display: flex;
    align-items: stretch;
    padding: 2px;
    font-size: 12px;
  }
  .zoom button {
    display: grid;
    place-items: center;
    min-width: 28px;
    padding: 4px 8px;
    border: none;
    border-radius: 7px;
    background: none;
    font: inherit;
    cursor: pointer;
  }
  .zoom button:hover:not(:disabled) {
    background: var(--hover);
  }
  .zoom button:disabled {
    cursor: default;
  }
  .level {
    display: grid;
    place-items: center;
    min-width: 46px;
    color: var(--muted);
    cursor: help;
    font-variant-numeric: tabular-nums;
  }
  .menu {
    position: absolute;
    z-index: 3;
    /* Absolute boxes are sized against the room to their right, which near
       the right edge is almost none; the flip is a transform and comes too
       late to help. max-content sizes to the text instead. */
    width: max-content;
    min-width: 200px;
    max-width: 300px;
    padding: 4px;
    font-size: 12px;
    /* Not `translate`: the flip is a transform, and both can run at once. */
    animation: fx-pop 0.16s var(--ease-out) backwards;
  }
  .menu .head {
    padding: 5px 8px 6px;
    border-bottom: 1px solid var(--line);
    margin-bottom: 4px;
  }
  .menu button {
    display: block;
    width: 100%;
    padding: 6px 8px;
    border: none;
    border-radius: 6px;
    background: none;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .menu button:hover,
  .menu button:focus-visible {
    background: var(--chosen);
  }
  .menu button.danger {
    color: var(--danger);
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
    width: max-content;
    max-width: 320px;
    padding: 8px 10px;
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .name {
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .path {
    color: var(--muted);
    margin-bottom: 3px;
    overflow-wrap: anywhere;
  }
  .failure {
    position: absolute;
    inset: auto 16px 16px;
    color: var(--danger);
  }
</style>
