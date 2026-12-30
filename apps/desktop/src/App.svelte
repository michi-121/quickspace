<script lang="ts">
  import { flushSync, onMount } from 'svelte';
  import * as ipc from './lib/ipc';
  import { FLAG_SCANNING, type Frame, type ScanEngine, type ScanProgress, type ScanSummary } from './lib/ipc';
  import { bytes, count, millis } from './lib/format';
  import Treemap from './lib/treemap/Treemap.svelte';
  import AdvisorPanel from './lib/advisor/AdvisorPanel.svelte';
  import SettingsDialog from './lib/advisor/SettingsDialog.svelte';
  import Cog from './lib/ui/Cog.svelte';
  import Icon from './lib/ui/Icon.svelte';
  import Mark from './lib/ui/Mark.svelte';
  import Segments from './lib/ui/Segments.svelte';
  import WhatsNew from './lib/WhatsNew.svelte';
  import {
    COLOR_MODES,
    MAX_ZOOM,
    SIZE_RAMP_TICKS,
    categoryCss,
    categoryTotals,
    sizeRampCss,
    type ColorMode,
  } from './lib/treemap/renderer';
  import type { FocusRequest } from './lib/treemap/camera';

  let frame = $state.raw<Frame | null>(null);
  let path = $state('');
  let scanning = $state(false);
  let progress = $state.raw<ScanProgress | null>(null);
  let summary = $state.raw<ScanSummary | null>(null);
  /** What the footer says about the last thing that happened, and whether it went wrong. */
  let message = $state('');
  let failed = $state(false);

  function say(text: string, error = false) {
    [message, failed] = [text, error];
  }
  let places = $state<string[]>([]);
  let colorMode = $state<ColorMode>('branch');
  let exporting = $state(false);
  let manager = $state('file manager');
  /** The item the confirmation dialog is asking about; null when it is closed. */
  let doomed = $state.raw<ipc.Item | null>(null);
  /** The same, but kept while the dialog goes, so it doesn't empty on the way out. */
  let named = $state.raw<ipc.Item | null>(null);
  let deleting = $state(false);
  let confirm = $state.raw<HTMLDialogElement | null>(null);
  /** The AI advice panel: its settings, its last result, and what has been deleted since the scan. */
  let advisor = $state.raw<ipc.AdvisorSettings | null>(null);
  let claude = $state.raw<ipc.ClaudeStatus | null>(null);
  let analysis = $state.raw<ipc.Analysis | null>(null);
  let deleted = $state.raw<ipc.Deleted[]>([]);
  let panelOpen = $state(false);
  let settingsDialog = $state.raw<SettingsDialog | null>(null);
  /** Last navigation: Rust layout time and click-to-screen time. */
  let timing = $state.raw<{ layoutMs: number; totalMs: number } | null>(null);

  let map = $state.raw<Treemap | null>(null);
  let maxDepth = $state<number>(3);

  function lessDetail() {
    maxDepth = Math.max(1, maxDepth - 1);
    requestLayout();
  }

  function moreDetail() {
    maxDepth = Math.min(10, maxDepth + 1);
    requestLayout();
  }
  let view: ipc.View = { folder: 0, width: 0, height: 0, open: [] };
  let scanToken = 0;
  let inflight = false;
  let again = false;
  let navigatedAt = 0;
  /** Bumped when a zoom onto a folder starts and when it lands, so a layout begun before either is dropped instead of replacing the frame that zoom made. */
  let layoutSeq = 0;

  let crumbs = $derived(frame?.header.crumbs ?? []);
  /** The scanner running or last run; a walk can take over from a failed MFT scan mid-way. */
  let engine = $derived((scanning ? progress?.engine : summary?.engine) ?? null);
  /** The folder on screen isn't fully scanned yet, so its totals will still grow. */
  let partial = $derived(frame !== null && (frame.header.flags & FLAG_SCANNING) !== 0);
  /** Legend rows: bytes per file type among the tiles actually drawn. */
  let typeTotals = $derived(frame && colorMode === 'type' ? categoryTotals(frame) : []);

  /** The two colour modes that have a legend box, and how each is shown. The choice is remembered. */
  type LegendId = 'type' | 'size';
  interface LegendState {
    /** Only the title row is shown. */
    collapsed: boolean;
    /** Not shown at all, until the Legend button brings it back. */
    hidden: boolean;
  }
  const LEGENDS: Record<LegendId, string> = { type: 'File types', size: 'Size' };
  const LEGEND_KEY = 'quickspace.legends';

  function loadLegends(): Record<LegendId, LegendState> {
    const saved: Partial<Record<LegendId, Partial<LegendState>>> = {};
    try {
      Object.assign(saved, JSON.parse(localStorage.getItem(LEGEND_KEY) ?? '{}'));
    } catch {
      // Blocked or unreadable storage: every legend starts open.
    }
    const read = (id: LegendId): LegendState => ({
      collapsed: saved[id]?.collapsed === true,
      hidden: saved[id]?.hidden === true,
    });
    return { type: read('type'), size: read('size') };
  }

  let legends = $state(loadLegends());
  $effect(() => {
    const json = JSON.stringify(legends);
    try {
      localStorage.setItem(LEGEND_KEY, json);
    } catch {
      // Not remembered this time.
    }
  });
  /** The legend on screen for this colour mode, if it has anything to say. */
  let legendId = $derived<LegendId | null>(
    frame && frame.count > 0 && (colorMode === 'size' || (colorMode === 'type' && typeTotals.length > 0))
      ? colorMode
      : null,
  );

  onMount(async () => {
    loadClaude();
    const settled = loadAdvisor();
    [places, manager] = await Promise.all([ipc.places(), ipc.fileManager()]);
    const asked = await ipc.startupPath();
    await settled;
    if (advisor) [colorMode, maxDepth] = [advisor.colours, advisor.detail];
    // Anything the user started meanwhile goes first.
    if (scanning || summary) return;
    const initial = asked ?? (advisor?.rescan ? advisor.last_scan : null);
    if (initial) startScan(initial);
  });

  /** Reads the advisor's saved settings; the panel works without them, showing the setup step. */
  async function loadAdvisor() {
    try {
      advisor = await ipc.advisorSettings();
    } catch (e) {
      say(`Couldn't read the AI advice settings: ${e}`, true);
    }
  }

  /** Kept here, not in the card: the start screen makes a new one each time it is shown. */
  function newsSeen() {
    if (!advisor) return;
    advisor = { ...advisor, last_seen_version: advisor.version };
    ipc.advisorSave({ last_seen_version: advisor.version }).catch((e) => say(`Couldn't save that you saw the news: ${e}`, true));
  }

  let update = $state.raw<ipc.UpdateInfo | null>(null);

  async function lookForUpdate() {
    update = await ipc.checkUpdate();
  }

  // Shortly after the start and then twice a day, unless switched off. Offline is no news.
  onMount(() => {
    const look = () => {
      if (advisor?.check_updates) lookForUpdate().catch(() => {});
    };
    const soon = setTimeout(look, 5_000);
    const often = setInterval(look, 12 * 60 * 60 * 1000);
    return () => {
      clearTimeout(soon);
      clearInterval(often);
    };
  });

  /** Looks for Claude Code. Starts it for its version and sign-in, so not on every settings change. */
  async function loadClaude() {
    try {
      claude = await ipc.advisorClaudeStatus();
    } catch (e) {
      claude = { ...ipc.NO_CLAUDE, problem: String(e) };
    }
  }

  async function startScan(target: string) {
    target = target.trim();
    if (!target) return;
    path = target;
    map?.resetZoom();
    const token = ++scanToken;
    try {
      target = await ipc.resolvePath(target);
    } catch {
      // Scanned as typed; the scan says what is wrong with it.
    }
    if (token !== scanToken) return;
    path = target;
    // Advice describes one scan: node ids from an earlier one would name other items.
    [analysis, deleted, kept] = [null, [], null];
    [scanning, progress, summary, frame, timing] = [true, null, null, null, null];
    say('');
    view = { ...view, folder: 0, open: [] };
    try {
      const result = await ipc.scan(target, { ...view, max_depth: maxDepth }, (f) => {
        if (token === scanToken && scanning) {
          frame = f;
          progress = f.header.scan ?? progress;
        }
      });
      if (token !== scanToken) return;
      [summary, scanning] = [result, false];
      if (advisor?.rescan) ipc.advisorSave({ last_scan: target }).catch(() => {});
      requestLayout();
    } catch (e) {
      if (token !== scanToken) return;
      scanning = false;
      frame = null;
      if (e === 'cancelled') say('Scan stopped.');
      else say(String(e), true);
    }
  }

  /** Lays out `view` from the finished tree; coalesces requests made while one is in flight. */
  async function requestLayout() {
    if (!view.width || !view.height) return;
    // On the start screen a kept scan must not draw itself.
    if (!scanning && !summary) return;
    if (inflight) {
      again = true;
      return;
    }
    inflight = true;
    const seq = layoutSeq;
    try {
      const f = await ipc.layout({ ...view, max_depth: maxDepth, types: colorMode === 'type' });
      if (f && !scanning && seq === layoutSeq) frame = f;
    } catch {
      // Nothing scanned yet.
    }
    inflight = false;
    if (again) {
      again = false;
      requestLayout();
    }
  }

  /** Folder and merged tiles only know their type in a frame asked for with types, so switching to it lays out again. */
  function setColorMode(mode: ColorMode) {
    if (mode === colorMode) return;
    colorMode = mode;
    if (mode === 'type' && !scanning) requestLayout();
  }

  /** A setting for how the treemap starts also counts for the one on screen. */
  async function changeGeneral(update: Parameters<typeof ipc.advisorSave>[0]) {
    if (update.rescan && summary) update.last_scan = path;
    await ipc.advisorSave(update);
    await loadAdvisor();
    if (update.colours) setColorMode(update.colours);
    if (update.detail && update.detail !== maxDepth) {
      maxDepth = update.detail;
      requestLayout();
    }
  }

  function navigate(folder: number) {
    if (folder === view.folder) return;
    // A folder always opens whole; a zoom belongs to the folder it was made in.
    map?.resetZoom();
    view = { ...view, folder, open: [] };
    navigatedAt = performance.now();
    requestLayout();
  }

  /**
   * Zooms onto a folder for the treemap: the frame laid out at the zoom where
   * its tile fills the window, with the folder, and the ones it is inside that
   * were zoomed into before, drawn open however deep they are. Sets the frame
   * itself; null if it can't be worked out (a scan is running, or it failed).
   */
  async function focusOn(request: FocusRequest): Promise<Frame | null> {
    if (scanning || !summary) return null;
    const seq = ++layoutSeq;
    const { node, ancestors } = request;
    const open = [...(view.open ?? []).filter((n) => n !== node && ancestors.includes(n)), node];
    let fitted: Frame | null = null;
    try {
      fitted = await ipc.focus(
        { ...view, width: request.width, height: request.height, max_depth: maxDepth, types: colorMode === 'type', open },
        node,
        request.zoom,
        MAX_ZOOM,
        request.margin,
      );
    } catch {
      // Falls back to a guess; the next layout fixes the picture.
    }
    if (!fitted || seq !== layoutSeq || scanning) return null;
    layoutSeq++;
    view = { ...view, width: fitted.header.width, height: fitted.header.height, open };
    frame = fitted;
    return fitted;
  }

  /** The scan left behind for the start screen, so it can be opened again. */
  let kept = $state.raw<{ frame: Frame; summary: ScanSummary; path: string; analysis: ipc.Analysis | null; deleted: ipc.Deleted[] } | null>(null);

  /** Back to the screen the app starts with. A finished scan stays at hand; a running one stops. */
  function toStart() {
    if (scanning) ipc.cancelScan();
    kept = !scanning && frame && summary ? { frame, summary, path, analysis, deleted } : null;
    scanToken++;
    layoutSeq++;
    map?.resetZoom();
    [scanning, progress, summary, frame, timing] = [false, null, null, null, null];
    [analysis, deleted, path] = [null, [], ''];
    say('');
  }

  function reopen() {
    if (!kept) return;
    // An analysis that ran on meanwhile is newer than the kept one.
    [frame, summary, path, analysis, deleted] = [kept.frame, kept.summary, kept.path, analysis ?? kept.analysis, kept.deleted];
    kept = null;
    requestLayout();
  }

  function up() {
    if (crumbs.length > 1) navigate(crumbs[crumbs.length - 2][0]);
  }

  /** Back to the whole scanned drive or folder, unzoomed. */
  function fullView() {
    map?.resetZoom();
    navigate(0);
  }

  function resized(width: number, height: number, zoom: number) {
    // Back at 1x nothing is zoomed into any more.
    view = { ...view, width, height, open: zoom > 1 ? view.open : [] };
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

  /** Saves the treemap as it stands, captioned with the folder and its totals. */
  async function exportImage() {
    if (!map || !frame || exporting) return;
    exporting = true;
    try {
      const detail = `${bytes(frame.header.size)} · ${count(frame.header.items)} items${partial ? ' so far' : ''}`;
      const png = await map.toPng(frame.header.path, `${detail} · ${new Date().toLocaleDateString()}`);
      const saved = await ipc.exportPng(png);
      say(saved ? `Saved ${saved}` : '');
    } catch (e) {
      say(`Couldn't save the image: ${e}`, true);
    }
    exporting = false;
  }

  async function reveal(node: number) {
    try {
      await ipc.reveal(node);
    } catch (e) {
      say(String(e), true);
    }
  }

  /** Opens the confirmation. Nothing is deleted until it is confirmed. */
  function askDelete(item: ipc.Item) {
    // Drawn before it opens: Cancel can only take the focus once it is there.
    flushSync(() => (doomed = named = item));
    try {
      if (!confirm) throw new Error('the dialog is missing');
      confirm.showModal();
    } catch (e) {
      // Without the confirmation there is no delete, and a stale `doomed`
      // would keep the keyboard shortcuts switched off.
      doomed = null;
      say(`Couldn't open the delete confirmation: ${e}`, true);
    }
  }

  async function confirmDelete() {
    if (!doomed || deleting) return;
    deleting = true;
    const item = doomed;
    try {
      const gone = await ipc.deleteToTrash(item.node);
      deleted = [...deleted, gone];
      say(`Moved ${gone.path} to the Recycle Bin · ${bytes(gone.size)} freed`);
      // Standing inside what just went: step out to the folder that held it.
      if (crumbs.some(([node]) => node === item.node)) view = { ...view, folder: gone.parent };
      requestLayout();
    } catch (e) {
      say(`Couldn't delete ${item.path}: ${e}`, true);
    }
    deleting = false;
    confirm?.close();
  }

  const FALLBACK_TAG: Partial<Record<NonNullable<ScanEngine['fallback']>, string>> = {
    not_elevated: 'not admin',
    not_ntfs: 'not NTFS',
    not_local: 'not a local drive',
    failed: 'MFT failed',
  };

  /** How fast the last view was, for whoever hovers the footer. */
  let speed = $derived(
    frame
      ? `${count(frame.count)} tiles · ${bytes(frame.byteLength)} frame · layout ${millis(frame.header.layout_us / 1000)} ms` +
          (timing ? ` · click to screen ${millis(timing.totalMs)} ms` : '')
      : undefined,
  );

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
    // The confirmation is modal: navigating or zooming behind it would change
    // what the map shows while the dialog still names the old item. The same
    // goes for any other dialog: its buttons and fields must keep their keys.
    if (doomed || document.querySelector('dialog[open]')) return;
    const typing = e.target instanceof HTMLInputElement;
    if ((e.ctrlKey || e.metaKey) && e.key === ',') {
      e.preventDefault();
      return settingsDialog?.open('general');
    }
    if ((e.key === 'Backspace' && !typing) || (e.altKey && e.key === 'ArrowLeft')) {
      e.preventDefault();
      return up();
    }
    if (typing || e.ctrlKey || e.altKey || e.metaKey) return;
    if (e.key === 'Home') fullView();
    else if (e.key === '+' || e.key === '=') map?.zoomBy(1.6);
    else if (e.key === '-' || e.key === '_') map?.zoomBy(1 / 1.6);
    else if (e.key === '0') map?.resetZoom();
    else return;
    e.preventDefault();
  }
</script>

<svelte:window onkeydown={keydown} />

<main>
  <header>
    {#if frame || scanning}
      <button type="button" class="btn start" title="Back to the start screen{scanning ? ' (stops the scan)' : ''}" onclick={toStart}
        ><Mark size={20} />Start</button
      >
    {/if}
    <form
      onsubmit={(e) => {
        e.preventDefault();
        startScan(path);
      }}
    >
      <div class="target">
        <Icon name="folder" />
        <input class="field" bind:value={path} placeholder="Folder or drive to scan, e.g. C:\Users, c/ or ~/Downloads" spellcheck="false" aria-label="Folder to scan" />
      </div>
      <button type="button" class="btn" onclick={browse}>Browse…</button>
      {#if scanning}
        <button type="button" class="btn" onclick={() => ipc.cancelScan()}>Stop</button>
      {:else}
        <button type="submit" class="btn primary" disabled={!path.trim()}>Scan</button>
      {/if}
    </form>
    <button
      type="button"
      class="icon-btn"
      disabled={!frame || frame.count === 0 || exporting}
      title={exporting ? 'Saving…' : 'Save the treemap as it looks now, as a picture'}
      aria-label="Save as a picture"
      onclick={exportImage}><Icon name="image" size={18} /></button
    >
    <button
      type="button"
      class="btn"
      class:on={panelOpen}
      aria-pressed={panelOpen}
      title="Ask an AI model what could be cleaned up"
      onclick={() => (panelOpen = !panelOpen)}><Icon name="advice" />Advice</button
    >
    {#if update?.newer}
      <button type="button" class="btn small update fx-pop" title="Version {update.latest} is out" onclick={() => settingsDialog?.open('general')}
        >Update {update.latest}</button
      >
    {/if}
    <button type="button" class="icon-btn" title="Settings (Ctrl+,)" aria-label="Settings" onclick={() => settingsDialog?.open('general')}
      ><Cog size={18} /></button
    >
  </header>

  {#if frame}
  <nav aria-label="Folder path">
    <div class="crumbs">
      <button
        class="icon-btn"
        disabled={crumbs.length === 1 && !(map?.zoomedIn() ?? false)}
        title="Back to the whole {crumbs[0]?.[1]} view (Home)"
        aria-label="Whole drive"
        onclick={fullView}><Icon name="home" /></button
      >
      {#each crumbs as [node, name], i (node)}
        {#if i > 0}<span class="chevron"><Icon name="right" size={12} /></span>{/if}
        <button class="crumb" disabled={i === crumbs.length - 1} onclick={() => navigate(node)}>{name}</button>
      {/each}
    </div>
    <div class="right">
      <span class="total">{bytes(frame.header.size)} · {count(frame.header.items)} items{partial ? ' so far' : ''}</span>
      <div class="detail" role="group" aria-label="Level of detail">
        <button class="icon-btn" disabled={maxDepth <= 1} title="Less detail: group folders earlier" aria-label="Less detail" onclick={lessDetail}><Icon name="minus" size={13} /></button>
        <span title="How many folders deep the treemap draws">Detail {maxDepth}</span>
        <button class="icon-btn" disabled={maxDepth >= 10} title="More detail: draw deeper folders" aria-label="More detail" onclick={moreDetail}><Icon name="plus" size={13} /></button>
      </div>
      <Segments label="Colour tiles by" options={COLOR_MODES} value={colorMode} onchange={setColorMode} />
      {#if legendId}
        {@const id = legendId}
        <button
          class="btn small"
          class:on={!legends[id].hidden}
          aria-pressed={!legends[id].hidden}
          title={legends[id].hidden ? 'Show the legend' : 'Hide the legend'}
          onclick={() => (legends[id].hidden = !legends[id].hidden)}>Legend</button
        >
      {/if}
    </div>
  </nav>
  {/if}

  <div class="content">
  <section class="map">
    <Treemap
      bind:this={map}
      {frame}
      {manager}
      mode={colorMode}
      onopen={navigate}
      onreveal={reveal}
      ondelete={askDelete}
      onup={up}
      onresize={resized}
      onfocus={focusOn}
      onpaint={painted}
    />

    {#if legendId && !legends[legendId].hidden}
      {@const id = legendId}
      <div class="legend float fx-pop">
        <div class="head">
          <button
            class="fold"
            aria-expanded={!legends[id].collapsed}
            title={legends[id].collapsed ? 'Show the legend' : 'Fold the legend up to its title'}
            onclick={() => (legends[id].collapsed = !legends[id].collapsed)}
          >
            <span class="caret" class:shut={legends[id].collapsed}><Icon name="down" size={11} /></span>{LEGENDS[id]}
          </button>
          <button
            class="close"
            title="Hide the legend (the Legend button beside the colour modes brings it back)"
            aria-label="Hide the legend"
            onclick={() => (legends[id].hidden = true)}><Icon name="close" size={11} /></button
          >
        </div>
        {#if !legends[id].collapsed}
          <div
            class="body"
            title={id === 'size'
              ? 'Covers the tiles on screen; items merged into a “small items” tile aren’t counted.'
              : 'A file is coloured by its own type. A folder shown closed, or a tile of merged small items, is coloured by the type that makes up most of its space (Mixed if none reaches half). Covers the tiles on screen.'}
          >
            {#if id === 'size'}
              <div class="ramp" style:background={sizeRampCss()}></div>
              <div class="ticks">
                {#each SIZE_RAMP_TICKS as tick}<span>{bytes(tick)}</span>{/each}
              </div>
            {:else}
              {#each typeTotals as row (row.category.id)}
                <div class="row" title={row.category.hint || undefined}>
                  <span class="swatch" style:background={categoryCss(row.category)}></span>
                  <span class="label">{row.category.label}</span>
                  <span class="amount">{bytes(row.bytes)}</span>
                </div>
                {#if row.detail}<div class="detail">{row.detail}</div>{/if}
              {/each}
            {/if}
          </div>
        {/if}
      </div>
    {/if}

    {#if !frame || frame.count === 0}
      <div class="empty">
        {#if scanning && (!frame || partial)}
          <p class="fx-appear">Scanning {frame?.header.path ?? path}…</p>
          <div class="bar" class:unknown={progress?.fraction === undefined}>
            <span style:scale="{progress?.fraction ?? 0.3} 1"></span>
          </div>
        {:else if frame}
          <p>Nothing in this folder takes up disk space.</p>
        {:else}
          <div class="mark"><Mark size={64} /></div>
          <h1>What takes up the space?</h1>
          <p>Pick a drive or folder. Then click a folder in the picture to go into it, and Backspace to go back.</p>
          {#if kept}
            <button class="btn primary place back" onclick={reopen}><Icon name="right" />Back to {kept.path}</button>
          {/if}
          <div class="places">
            {#each places as place}
              <button class="btn place" onclick={() => startScan(place)}
                ><Icon name={place.length <= 3 ? 'drive' : 'home'} />{place}</button
              >
            {/each}
            <button class="btn place" onclick={browse}><Icon name="folder" />Browse…</button>
          </div>
          <WhatsNew settings={advisor} onseen={newsSeen} />
        {/if}
      </div>
    {/if}
  </section>

  <!-- Always mounted, so a running analysis and its result survive closing the panel. -->
  <div class="side" class:open={panelOpen}>
    <AdvisorPanel
      settings={advisor}
      {claude}
      ready={summary !== null && !scanning}
      bind:analysis
      {deleted}
      {manager}
      onsettingschanged={loadAdvisor}
      onopensettings={() => settingsDialog?.open('advice')}
      onclose={() => (panelOpen = false)}
      onshow={navigate}
      onreveal={reveal}
      ondelete={askDelete}
    />
  </div>
  </div>

  <SettingsDialog
    bind:this={settingsDialog}
    settings={advisor}
    {claude}
    onchange={loadAdvisor}
    onlook={loadClaude}
    ongeneral={changeGeneral}
    {update}
    oncheck={lookForUpdate}
  />

  <!-- Nothing here deletes anything until "Move to Recycle Bin" is pressed.
       Cancel comes first in the DOM, so it takes focus when the dialog opens
       and Enter dismisses rather than deletes. -->
  <dialog class="confirm" bind:this={confirm} onclose={() => (doomed = null)}>
    {#if named}
      <h2>Move to the Recycle Bin?</h2>
      <p class="name">{named.name}</p>
      <p class="path">{named.path}</p>
      <p class="meta">
        {#if named.kind === ipc.Kind.Dir}
          Folder · {count(named.items)} items inside · {bytes(named.size)} on disk
        {:else}
          {bytes(named.size)} on disk
        {/if}
      </p>
      {#if named.kind === ipc.Kind.Dir}
        <p class="warn">This folder and everything inside it will be moved.</p>
      {/if}
      <p class="note">It goes to the Recycle Bin, so you can put it back from there.</p>
      <div class="actions">
        <button class="btn" onclick={() => confirm?.close()} disabled={deleting}>Cancel</button>
        <button class="btn danger" onclick={confirmDelete} disabled={deleting}>
          {deleting ? 'Moving…' : 'Move to Recycle Bin'}
        </button>
      </div>
    {/if}
  </dialog>

  <footer title={speed}>
    {#if engine}
      <span
        class="engine"
        class:fast={engine.method === 'mft'}
        class:warn={engine.fallback === 'failed'}
        title={engineTitle(engine)}>{engineLabel(engine)}</span
      >
    {/if}
    <span class:error={failed}>
      {#if scanning && progress?.fraction !== undefined}
        {#if progress.fraction < 1}
          Reading the MFT · {Math.floor(progress.fraction * 100)}% · {count(progress.files)} files · {count(progress.dirs)}
          folders · {(progress.elapsed_ms / 1000).toFixed(1)} s
        {:else}
          Building the folder tree…
        {/if}
      {:else if scanning && progress}
        Scanning · {count(progress.files)} files · {count(progress.dirs)} folders · {(progress.elapsed_ms / 1000).toFixed(1)} s
      {:else if message}
        <!-- What just happened outranks the scan summary, which otherwise
             sits here for the rest of the session and hides every result. -->
        {message}
      {:else if summary}
        {count(summary.files)} files and {count(summary.dirs)} folders in {(summary.elapsed_ms / 1000).toFixed(1)} s
        {#if summary.unreadable}· {count(summary.unreadable)} unreadable{/if}
      {:else}
        {message}
      {/if}
    </span>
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
    gap: 8px;
    padding: 8px 12px 10px;
    border-bottom: 1px solid var(--line);
  }
  .start {
    padding-left: 7px;
  }
  form {
    display: flex;
    gap: 6px;
    flex: 1;
    min-width: 0;
  }
  .target {
    position: relative;
    flex: 1;
    min-width: 0;
    color: var(--muted);
  }
  .target :global(svg) {
    position: absolute;
    left: 10px;
    top: 50%;
    translate: 0 -50%;
    pointer-events: none;
  }
  .target input {
    box-sizing: border-box;
    width: 100%;
    padding-left: 34px;
    color: var(--text);
  }
  nav {
    display: flex;
    align-items: center;
    gap: 2px;
    min-height: 38px;
    padding: 0 12px 0 8px;
    border-bottom: 1px solid var(--line);
    overflow: hidden;
    white-space: nowrap;
  }
  .crumbs {
    display: flex;
    align-items: center;
    gap: 1px;
    min-width: 0;
    overflow-x: auto;
    scrollbar-width: none;
  }
  .crumb {
    padding: 3px 6px;
    border: none;
    border-radius: 6px;
    background: none;
    cursor: pointer;
  }
  .crumb:hover:not(:disabled) {
    background: var(--hover);
  }
  .crumb:disabled {
    opacity: 1;
    font-weight: 600;
    cursor: default;
  }
  .chevron {
    color: var(--muted);
  }
  .right {
    display: flex;
    align-items: center;
    gap: 12px;
    margin-left: auto;
    padding-left: 12px;
  }
  .total,
  .detail {
    color: var(--muted);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .detail {
    display: flex;
    align-items: center;
    gap: 2px;
  }
  .legend {
    position: absolute;
    left: 12px;
    bottom: 12px;
    z-index: 1;
    padding: 8px 10px;
    font-size: 11px;
    color: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .legend .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
  }
  .legend .body {
    margin-top: 5px;
    cursor: help;
  }
  .legend .head button {
    padding: 2px 4px;
    border: none;
    border-radius: 5px;
    background: none;
    color: var(--muted);
    font-size: 11px;
    cursor: pointer;
  }
  .legend .head button:hover {
    background: var(--hover);
    color: var(--text);
  }
  .legend .head .fold {
    display: flex;
    align-items: center;
    gap: 5px;
    color: var(--text);
    font-weight: 600;
  }
  .legend .caret {
    color: var(--muted);
    transition: rotate 0.2s var(--ease-out);
  }
  .legend .caret.shut {
    rotate: -90deg;
  }
  .ramp {
    width: 270px;
    height: 9px;
    border-radius: 3px;
  }
  .ticks {
    display: flex;
    justify-content: space-between;
    margin-top: 3px;
  }
  .legend .row {
    display: flex;
    align-items: center;
    gap: 7px;
    line-height: 1.65;
  }
  .swatch {
    width: 10px;
    height: 10px;
    border-radius: 3px;
    flex: none;
  }
  .legend .label {
    color: var(--text);
  }
  .legend .amount {
    margin-left: auto;
    padding-left: 14px;
  }
  /* What the unrecognised files are called, under the "Other" row. */
  .legend .detail {
    display: block;
    max-width: 220px;
    margin: -2px 0 3px 17px;
    font-size: 10.5px;
    line-height: 1.3;
  }
  .content {
    display: flex;
    flex: 1;
    min-height: 0;
  }
  .map {
    position: relative;
    flex: 1;
    min-width: 0;
    min-height: 0;
  }
  .side {
    display: none;
    min-height: 0;
  }
  .side.open {
    display: flex;
    animation: fx-side 0.28s var(--ease-out) backwards;
  }
  .empty {
    position: absolute;
    inset: 0;
    display: grid;
    place-content: center;
    justify-items: center;
    gap: 6px;
    padding: 16px;
    overflow-y: auto;
    text-align: center;
    color: var(--muted);
    pointer-events: none;
  }
  .mark {
    margin-bottom: 10px;
  }
  .empty p {
    margin: 0;
    max-width: 440px;
  }
  .empty h1 {
    margin: 0;
    font-size: 21px;
    font-weight: 600;
    letter-spacing: -0.01em;
    color: var(--text);
  }
  .places {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: 8px;
    margin-top: 16px;
    pointer-events: auto;
  }
  .place {
    padding: 8px 14px;
  }
  .back {
    margin-top: 16px;
    pointer-events: auto;
  }
  .place:not(:global(.primary)) {
    color: var(--text);
  }
  .bar {
    width: 220px;
    height: 4px;
    margin-top: 8px;
    border-radius: 2px;
    background: var(--panel-2);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    border-radius: 2px;
    background: var(--ink);
    transform-origin: left;
    transition: scale 0.25s var(--ease-out);
  }
  .bar.unknown span {
    animation: slide 1.4s ease-in-out infinite;
  }
  @keyframes slide {
    from {
      translate: -30% 0;
    }
    to {
      translate: 100% 0;
    }
  }
  footer {
    display: flex;
    align-items: center;
    gap: 12px;
    min-height: 18px;
    padding: 5px 12px;
    border-top: 1px solid var(--line);
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
    overflow: hidden;
    font-variant-numeric: tabular-nums;
  }
  .engine {
    padding: 0 8px;
    border: 1px solid var(--line-strong);
    border-radius: 9px;
    cursor: help;
  }
  .engine.fast {
    color: var(--accent);
  }
  .engine.warn,
  .error {
    color: var(--danger);
  }
  .confirm {
    width: min(460px, calc(100vw - 48px));
  }
  .confirm p {
    margin: 0;
  }
  .confirm .name {
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .confirm .path {
    margin: 2px 0 6px;
    color: var(--muted);
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .confirm .meta {
    color: var(--muted);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .confirm .warn {
    margin-top: 10px;
    color: var(--danger);
  }
  .confirm .note {
    margin-top: 10px;
    color: var(--muted);
    font-size: 12px;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 18px;
  }
</style>
