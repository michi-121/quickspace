<script lang="ts">
  import { onMount } from 'svelte';
  import * as ipc from './lib/ipc';
  import { FLAG_SCANNING, type Frame, type ScanEngine, type ScanProgress, type ScanSummary } from './lib/ipc';
  import { bytes, count, millis } from './lib/format';
  import Treemap from './lib/treemap/Treemap.svelte';

  let frame = $state.raw<Frame | null>(null);
  let path = $state('');
  let scanning = $state(false);
  let progress = $state.raw<ScanProgress | null>(null);
  let summary = $state.raw<ScanSummary | null>(null);
  let message = $state('');
  let places = $state<string[]>([]);
  /** Last navigation: Rust layout time and click-to-screen time. */
  let timing = $state.raw<{ layoutMs: number; totalMs: number } | null>(null);

  let view: ipc.View = { folder: 0, width: 0, height: 0 };
  let scanToken = 0;
  let inflight = false;
  let again = false;
  let navigatedAt = 0;

  let crumbs = $derived(frame?.header.crumbs ?? []);
  /** The scanner running or last run; a walk can take over from a failed MFT scan mid-way. */
  let engine = $derived((scanning ? progress?.engine : summary?.engine) ?? null);
  /** The folder on screen isn't fully scanned yet, so its totals will still grow. */
  let partial = $derived(frame !== null && (frame.header.flags & FLAG_SCANNING) !== 0);

  onMount(async () => {
    places = await ipc.places();
    const initial = await ipc.startupPath();
    if (initial) startScan(initial);
  });

  async function startScan(target: string) {
    target = target.trim();
    if (!target) return;
    path = target;
    const token = ++scanToken;
    [scanning, message, progress, summary, frame, timing] = [true, '', null, null, null, null];
    view = { ...view, folder: 0 };
    try {
      const result = await ipc.scan(target, view, (f) => {
        if (token === scanToken && scanning) {
          frame = f;
          progress = f.header.scan ?? progress;
        }
      });
      if (token !== scanToken) return;
      [summary, scanning] = [result, false];
      requestLayout();
    } catch (e) {
      if (token !== scanToken) return;
      scanning = false;
      frame = null;
      message = e === 'cancelled' ? 'Scan stopped.' : String(e);
    }
  }

  /** Lays out `view` from the finished tree; coalesces requests made while one is in flight. */
  async function requestLayout() {
    if (!view.width || !view.height) return;
    if (inflight) {
      again = true;
      return;
    }
    inflight = true;
    try {
      const f = await ipc.layout({ ...view });
      if (f && !scanning) frame = f;
    } catch {
      // Nothing scanned yet.
    }
    inflight = false;
    if (again) {
      again = false;
      requestLayout();
    }
  }

  function navigate(folder: number) {
    if (folder === view.folder) return;
    view = { ...view, folder };
    navigatedAt = performance.now();
    requestLayout();
  }

  function up() {
    if (crumbs.length > 1) navigate(crumbs[crumbs.length - 2][0]);
  }

  function resized(width: number, height: number) {
    view = { ...view, width, height };
    requestLayout();
  }

  /** Mid-scan this includes the wait for the next progress frame, up to ~100 ms. */
  function painted(f: Frame) {
    if (navigatedAt && f.header.folder === view.folder) {
      timing = { layoutMs: f.header.layout_us / 1000, totalMs: performance.now() - navigatedAt };
      navigatedAt = 0;
    }
  }

  async function browse() {
    const picked = await ipc.pickFolder();
    if (picked) startScan(picked);
  }

  const FALLBACK_TAG: Partial<Record<NonNullable<ScanEngine['fallback']>, string>> = {
    not_elevated: 'not admin',
    not_ntfs: 'not NTFS',
    not_local: 'not a local drive',
    failed: 'MFT failed',
  };

  function engineLabel(e: ScanEngine): string {
    if (e.method === 'mft') return 'Fast scan · MFT';
    const tag = e.fallback && FALLBACK_TAG[e.fallback];
    return tag ? `Standard scan · ${tag}` : 'Standard scan';
  }

  function engineTitle(e: ScanEngine): string {
    if (e.method === 'mft') {
      return "Read straight from the drive's NTFS Master File Table, which needs administrator rights.";
    }
    const walked = 'Folders were listed one by one.';
    if (!e.reason) return walked;
    const reason = e.reason[0].toUpperCase() + e.reason.slice(1);
    const hint =
      e.fallback === 'not_elevated' ? ' Run QuickSpace as administrator for fast scans of whole NTFS drives.' : '';
    return `${reason}. ${walked}${hint}`;
  }

  function keydown(e: KeyboardEvent) {
    const typing = e.target instanceof HTMLInputElement;
    if ((e.key === 'Backspace' && !typing) || (e.altKey && e.key === 'ArrowLeft')) {
      e.preventDefault();
      up();
    }
  }
</script>

<svelte:window onkeydown={keydown} />

<main>
  <header>
    <span class="brand">QuickSpace</span>
    <form
      onsubmit={(e) => {
        e.preventDefault();
        startScan(path);
      }}
    >
      <input bind:value={path} placeholder="Folder to scan, e.g. C:\Users" spellcheck="false" aria-label="Folder to scan" />
      <button type="button" onclick={browse}>Browse…</button>
      {#if scanning}
        <button type="button" class="stop" onclick={() => ipc.cancelScan()}>Stop</button>
      {:else}
        <button type="submit" class="primary" disabled={!path.trim()}>Scan</button>
      {/if}
    </form>
  </header>

  <nav aria-label="Folder path">
    {#each crumbs as [node, name], i (node)}
      {#if i > 0}<span class="chevron">›</span>{/if}
      <button class="crumb" disabled={i === crumbs.length - 1} onclick={() => navigate(node)}>{name}</button>
    {/each}
    {#if frame}
      <span class="total">{bytes(frame.header.size)} · {count(frame.header.items)} items{partial ? ' so far' : ''}</span>
    {/if}
  </nav>

  <section class="map">
    <Treemap {frame} onopen={navigate} onup={up} onresize={resized} onpaint={painted} />
    {#if !frame || frame.count === 0}
      <div class="empty">
        {#if scanning && (!frame || partial)}
          <p>
            Scanning {frame?.header.path ?? path}…
            {#if progress?.fraction !== undefined}{Math.floor(progress.fraction * 100)}%{/if}
          </p>
        {:else if frame}
          <p>Nothing in this folder takes up disk space.</p>
        {:else}
          <h1>Choose a folder to scan</h1>
          <p>Click a folder in the treemap to open it; Backspace or the breadcrumbs go back up.</p>
          <div class="places">
            {#each places as place}
              <button onclick={() => startScan(place)}>{place}</button>
            {/each}
            <button onclick={browse}>Browse…</button>
          </div>
        {/if}
      </div>
    {/if}
  </section>

  <footer>
    {#if engine}
      <span
        class="engine"
        class:fast={engine.method === 'mft'}
        class:warn={engine.fallback === 'failed'}
        title={engineTitle(engine)}>{engineLabel(engine)}</span
      >
    {/if}
    <span class:error={message && message !== 'Scan stopped.'}>
      {#if scanning && progress?.fraction !== undefined}
        {#if progress.fraction < 1}
          Reading the MFT · {Math.floor(progress.fraction * 100)}% · {count(progress.files)} files · {count(progress.dirs)}
          folders · {(progress.elapsed_ms / 1000).toFixed(1)} s
        {:else}
          Building the folder tree…
        {/if}
      {:else if scanning && progress}
        Scanning · {count(progress.files)} files · {count(progress.dirs)} folders · {(progress.elapsed_ms / 1000).toFixed(1)} s
      {:else if summary}
        {count(summary.files)} files and {count(summary.dirs)} folders in {(summary.elapsed_ms / 1000).toFixed(1)} s
        {#if summary.unreadable}· {count(summary.unreadable)} unreadable{/if}
        · tree {bytes(summary.tree_bytes)} in memory
      {:else}
        {message}
      {/if}
    </span>
    {#if frame}
      <span class="perf">
        {count(frame.count)} tiles · {bytes(frame.byteLength)} frame · layout {millis(frame.header.layout_us / 1000)} ms
        {#if timing}· click to screen {millis(timing.totalMs)} ms{/if}
      </span>
    {/if}
  </footer>
</main>

<style>
  main {
    display: flex;
    flex-direction: column;
    height: 100%;
  }
  header {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 8px 12px;
    background: var(--panel);
    border-bottom: 1px solid var(--line);
  }
  .brand {
    font-weight: 600;
    letter-spacing: 0.02em;
  }
  form {
    display: flex;
    gap: 6px;
    flex: 1;
    min-width: 0;
  }
  input {
    flex: 1;
    min-width: 0;
    padding: 5px 8px;
    border-radius: 5px;
    border: 1px solid var(--line);
    background: var(--bg);
  }
  input:focus {
    outline: 1px solid var(--accent);
  }
  button {
    padding: 5px 12px;
    border-radius: 5px;
    border: 1px solid var(--line);
    background: #262a31;
    cursor: pointer;
  }
  button:hover:not(:disabled) {
    background: #2f343c;
  }
  button:disabled {
    cursor: default;
    opacity: 0.5;
  }
  .primary {
    background: #2463c4;
    border-color: #2f72da;
  }
  .primary:hover:not(:disabled) {
    background: #2b6fd6;
  }
  .stop {
    background: #7a2a26;
    border-color: #93352f;
  }
  nav {
    display: flex;
    align-items: center;
    gap: 2px;
    min-height: 30px;
    padding: 0 8px;
    border-bottom: 1px solid var(--line);
    overflow: hidden;
    white-space: nowrap;
  }
  .crumb {
    padding: 2px 6px;
    border: none;
    background: none;
  }
  .crumb:disabled {
    opacity: 1;
    font-weight: 600;
  }
  .chevron {
    color: var(--muted);
  }
  .total {
    margin-left: auto;
    padding-left: 12px;
    color: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .map {
    position: relative;
    flex: 1;
    min-height: 0;
  }
  .empty {
    position: absolute;
    inset: 0;
    display: grid;
    place-content: center;
    justify-items: center;
    gap: 4px;
    text-align: center;
    color: var(--muted);
    pointer-events: none;
  }
  .empty h1 {
    margin: 0;
    font-size: 18px;
    font-weight: 600;
    color: var(--text);
  }
  .places {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: 6px;
    margin-top: 12px;
    pointer-events: auto;
  }
  footer {
    display: flex;
    gap: 16px;
    padding: 5px 12px;
    background: var(--panel);
    border-top: 1px solid var(--line);
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
    overflow: hidden;
    font-variant-numeric: tabular-nums;
  }
  .perf {
    margin-left: auto;
  }
  .engine {
    padding: 0 7px;
    border: 1px solid var(--line);
    border-radius: 9px;
    cursor: help;
  }
  .engine.fast {
    color: var(--accent);
    border-color: color-mix(in srgb, var(--accent) 45%, transparent);
  }
  .engine.warn {
    color: var(--danger);
    border-color: color-mix(in srgb, var(--danger) 45%, transparent);
  }
  .error {
    color: var(--danger);
  }
</style>
