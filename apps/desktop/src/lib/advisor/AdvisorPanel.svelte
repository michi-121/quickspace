<script lang="ts">
  import * as ipc from '../ipc';
  import type {
    Analysis,
    AdvisorSettings,
    AdviceAction,
    AdviceCategory,
    Confidence,
    Recommendation,
    Risk,
  } from '../ipc';
  import { flip } from 'svelte/animate';
  import { prefersReducedMotion } from 'svelte/motion';
  import { fade } from 'svelte/transition';
  import { bytes, count } from '../format';
  import Cog from '../ui/Cog.svelte';
  import Icon from '../ui/Icon.svelte';
  import Picker from '../ui/Picker.svelte';
  import Segments from '../ui/Segments.svelte';

  interface Props {
    settings: AdvisorSettings | null;
    /** Claude Code on this computer; null while it is being looked for. */
    claude: ipc.ClaudeStatus | null;
    /** The finished scan is there to analyze. */
    ready: boolean;
    /** The result. The owner keeps it, so it survives closing the panel. */
    analysis: Analysis | null;
    /** What has been moved to the Recycle Bin since the scan. */
    deleted: ipc.Deleted[];
    /** What this desktop calls its file manager. */
    manager: string;
    /** The settings changed; the owner reloads them. */
    onsettingschanged: () => void;
    onopensettings: () => void;
    onclose: () => void;
    /** Open a folder in the treemap. */
    onshow: (folder: number) => void;
    onreveal: (node: number) => void;
    /** The owner confirms, then moves it to the Recycle Bin. */
    ondelete: (item: ipc.Item) => void;
  }
  let {
    settings,
    claude,
    ready,
    analysis = $bindable(null),
    deleted,
    manager,
    onsettingschanged,
    onopensettings,
    onclose,
    onshow,
    onreveal,
    ondelete,
  }: Props = $props();

  let busy = $state(false);
  let error = $state('');
  let elapsed = $state(0);
  /** Told apart so an answer that arrives after a cancel, or after a newer run began, is ignored. */
  let run = 0;

  let sheet = $state.raw<HTMLDialogElement | null>(null);
  let preview = $state.raw<ipc.Preview | null>(null);
  let previewError = $state('');
  /** Asking for consent before the first analysis, or just looking. */
  let consenting = $state(false);
  let agreeing = $state(false);

  let source = $derived(ipc.sourceOf(settings, claude));
  /** The chosen source can answer. */
  let able = $derived(source === 'claude' ? ipc.claudeReady(settings, claude) : !!settings?.has_key);
  let consented = $derived(source === 'claude' ? settings?.claude_consented : settings?.consented);
  let modelName = $derived(
    source === 'claude'
      ? `Claude ${ipc.CLAUDE_MODELS[settings?.claude_model ?? ''] ?? ''}`.trim()
      : (settings?.model ?? ''),
  );
  /** Offered side by side once there is a choice. */
  const SOURCES = [
    { id: 'claude', label: 'Claude Code', hint: 'Your Claude subscription, through Claude Code on this computer' },
    { id: 'open_router', label: 'OpenRouter', hint: 'A model on openrouter.ai, paid per answer with your own key' },
  ] as const;

  async function choose(next: ipc.Source) {
    try {
      await ipc.advisorSave({ source: next });
      error = '';
      onsettingschanged();
    } catch (e) {
      error = String(e);
    }
  }

  let freed = $derived(deleted.reduce((sum, d) => sum + d.size, 0));

  $effect(() => {
    if (!busy) return;
    const started = performance.now();
    elapsed = 0;
    const timer = setInterval(() => (elapsed = Math.floor((performance.now() - started) / 1000)), 500);
    return () => clearInterval(timer);
  });

  async function openPreview(forConsent: boolean) {
    consenting = forConsent;
    preview = null;
    previewError = '';
    try {
      sheet?.showModal();
    } catch {
      // Already open.
    }
    try {
      preview = await ipc.advisorPreview(source);
    } catch (e) {
      previewError = String(e);
    }
  }

  function analyze() {
    if (!able) return onopensettings();
    // The first time, show exactly what leaves the machine and ask.
    if (!consented) return openPreview(true);
    return start();
  }

  async function agree() {
    agreeing = true;
    try {
      await ipc.advisorSave(source === 'claude' ? { claude_consented: true } : { consented: true });
      onsettingschanged();
      sheet?.close();
      await start();
    } catch (e) {
      previewError = String(e);
    }
    agreeing = false;
  }

  async function start() {
    const mine = ++run;
    busy = true;
    error = '';
    try {
      const result = await ipc.advisorAnalyze(source);
      if (mine === run) analysis = result;
    } catch (e) {
      if (mine === run && e !== 'cancelled') error = String(e);
    }
    if (mine === run) busy = false;
  }

  function cancel() {
    run++;
    busy = false;
    ipc.advisorCancel();
  }

  const RISK: Record<Risk, string> = { safe: 'Safe', low: 'Low risk', medium: 'Check first', high: 'Risky' };
  const CONFIDENCE: Record<Confidence, string> = { high: 'Confident', medium: 'Fairly sure', low: 'Unsure' };
  const ACTION: Record<AdviceAction, string> = {
    delete: 'Delete',
    review: 'Review',
    move_or_archive: 'Move or archive',
    use_system_tool: 'Use a system tool',
  };
  const CATEGORY: Record<AdviceCategory, string> = {
    cache: 'Cache',
    temp: 'Temporary files',
    build_or_dependencies: 'Build output or dependencies',
    logs_and_dumps: 'Logs and dumps',
    installers_and_images: 'Installers and disk images',
    old_downloads: 'Old downloads',
    virtual_disk: 'Virtual disk',
    media: 'Media',
    system: 'System',
    other: 'Other',
  };

  function age(days: number): string {
    if (days < 1) return 'changed today';
    if (days < 60) return `last changed ${days} days ago`;
    if (days < 730) return `last changed ${Math.round(days / 30)} months ago`;
    return `last changed ${Math.round(days / 365)} years ago`;
  }

  function gone(rec: Recommendation): boolean {
    const sep = rec.path.includes('\\') ? '\\' : '/';
    return deleted.some((d) => d.path === rec.path || rec.path.startsWith(d.path.endsWith(sep) ? d.path : d.path + sep));
  }

  // Sorting and filtering the list. The sort is remembered; the filters are for
  // one answer and go when a new one arrives, since its categories may differ.
  type Sort = 'suggested' | 'size' | 'risk' | 'confidence' | 'age';
  const SORTS: Record<Sort, string> = {
    suggested: 'Suggested order',
    size: 'Largest first',
    risk: 'Safest first',
    confidence: 'Most confident first',
    age: 'Oldest first',
  };
  const SORT_KEY = 'quickspace.advisor.sort';
  const RISK_ORDER: Risk[] = ['safe', 'low', 'medium', 'high'];
  const CONFIDENCE_ORDER: Confidence[] = ['high', 'medium', 'low'];

  function loadSort(): Sort {
    try {
      const saved = localStorage.getItem(SORT_KEY);
      if (saved && saved in SORTS) return saved as Sort;
    } catch {
      // Blocked or unreadable storage: the model's order.
    }
    return 'suggested';
  }

  let sort = $state<Sort>(loadSort());
  $effect(() => {
    const chosen = sort;
    try {
      localStorage.setItem(SORT_KEY, chosen);
    } catch {
      // Not remembered this time.
    }
  });

  /** Risks to show; none picked shows them all. */
  let risks = $state<Risk[]>([]);
  let category = $state<AdviceCategory | 'all'>('all');
  let deletableOnly = $state(false);
  let hideRemoved = $state(false);

  $effect.pre(() => {
    void analysis;
    clearFilters();
  });

  let filtering = $derived(risks.length > 0 || category !== 'all' || deletableOnly || hideRemoved);

  function clearFilters() {
    risks = [];
    category = 'all';
    deletableOnly = false;
    hideRemoved = false;
  }

  function toggleRisk(risk: Risk) {
    risks = risks.includes(risk) ? risks.filter((r) => r !== risk) : [...risks, risk];
  }

  const deletable = (rec: Recommendation) => rec.action === 'delete' && !rec.protected;

  /** How many recommendations have each value, for the choices worth offering. */
  function tally<K extends string>(key: (rec: Recommendation) => K): Map<K, number> {
    const counts = new Map<K, number>();
    for (const rec of analysis?.recommendations ?? []) counts.set(key(rec), (counts.get(key(rec)) ?? 0) + 1);
    return counts;
  }
  let riskCounts = $derived(tally((rec) => rec.risk));
  let categoryCounts = $derived(tally((rec) => rec.category));

  const bySize = (a: Recommendation, b: Recommendation) => b.size - a.size;
  const COMPARE: Record<Exclude<Sort, 'suggested'>, (a: Recommendation, b: Recommendation) => number> = {
    size: bySize,
    risk: (a, b) => RISK_ORDER.indexOf(a.risk) - RISK_ORDER.indexOf(b.risk) || bySize(a, b),
    confidence: (a, b) =>
      CONFIDENCE_ORDER.indexOf(a.confidence) - CONFIDENCE_ORDER.indexOf(b.confidence) ||
      RISK_ORDER.indexOf(a.risk) - RISK_ORDER.indexOf(b.risk) ||
      bySize(a, b),
    // Items without an age go last.
    age: (a, b) => (b.age_days ?? -1) - (a.age_days ?? -1) || bySize(a, b),
  };

  let shown = $derived.by(() => {
    const recs = (analysis?.recommendations ?? []).filter(
      (rec) =>
        (risks.length === 0 || risks.includes(rec.risk)) &&
        (category === 'all' || rec.category === category) &&
        (!deletableOnly || deletable(rec)) &&
        (!hideRemoved || !gone(rec)),
    );
    return sort === 'suggested' ? recs : recs.sort(COMPARE[sort]);
  });

  /** A run costs a cent or so, so digits below the cent matter. */
  const dollars = (n: number) =>
    n === 0 ? '$0.00' : n < 0.0001 ? '< $0.0001' : `$${n.toFixed(n < 0.01 ? 4 : n < 1 ? 3 : 2)}`;

  const tokens = (usage: NonNullable<Analysis['usage']>) =>
    `${count(usage.prompt_tokens + usage.completion_tokens)} tokens (${count(usage.prompt_tokens)} in, ${count(usage.completion_tokens)} out)`;

  /** What the delete confirmation and the treemap's own menu take. */
  function asItem(rec: Recommendation): ipc.Item {
    return {
      node: rec.node,
      name: rec.name,
      path: rec.path,
      kind: rec.kind,
      size: rec.size,
      items: rec.items,
    };
  }
</script>

<aside class="advisor" aria-label="AI cleanup advice">
  <header>
    <h2>AI advice</h2>
    <button class="icon-btn" title="Settings" aria-label="AI advice settings" onclick={onopensettings}><Cog size={16} /></button>
    <button class="icon-btn" title="Close" aria-label="Close the AI panel" onclick={onclose}><Icon name="close" /></button>
  </header>

  <div class="body">
    {#if busy}
      <div class="center">
        <p class="spinner" aria-hidden="true"></p>
        <p>Asking {modelName}…</p>
        <p class="muted">{elapsed} s · this can take up to a minute</p>
        <button class="btn" onclick={cancel}>Cancel</button>
      </div>
    {:else}
      {#if error}
        <p class="error" role="alert">{error}</p>
      {/if}

      {#if analysis}
        {@const usage = analysis.usage}
        <section class="summary">
          <p>{analysis.summary}</p>
          {#if analysis.partial}
            <p class="partial">
              The answer was cut off, so this is the part that was finished. A model that thinks less or can write
              more gives a whole one.
            </p>
          {/if}
          {#if analysis.reclaimable_bytes > 0}
            <p class="big">
              Up to <strong>{bytes(analysis.reclaimable_bytes)}</strong> could be freed
              <span class="muted">by the safe and low-risk deletions below</span>
            </p>
          {/if}
          {#if freed > 0}<p class="freed">You've freed {bytes(freed)} so far.</p>{/if}
        </section>

        <div class="filters" role="group" aria-label="Sort and filter the recommendations">
          <div class="line">
            <Picker
              label="Sort"
              options={Object.entries(SORTS).map(([id, label]) => ({ id, label }))}
              value={sort}
              onchange={(id) => (sort = id as Sort)}
            />
            {#if categoryCounts.size > 1}
              <Picker
                label="Kind"
                options={[
                  { id: 'all', label: 'All kinds', detail: String(analysis.recommendations.length) },
                  ...Object.entries(CATEGORY)
                    .filter(([id]) => categoryCounts.has(id as AdviceCategory))
                    .map(([id, label]) => ({ id, label, detail: String(categoryCounts.get(id as AdviceCategory)) })),
                ]}
                value={category}
                onchange={(id) => (category = id as typeof category)}
              />
            {/if}
          </div>
          {#if riskCounts.size > 1}
            <div class="line chips" class:picking={risks.length > 0}>
              {#each RISK_ORDER as risk}
                {@const n = riskCounts.get(risk)}
                {#if n}
                  <button
                    class="chip risk {risk}"
                    class:on={risks.includes(risk)}
                    aria-pressed={risks.includes(risk)}
                    title="Show only these; pick several to combine"
                    onclick={() => toggleRisk(risk)}>{RISK[risk]} <span class="n">{n}</span></button
                  >
                {/if}
              {/each}
            </div>
          {/if}
          <div class="line">
            <label class="check"><input type="checkbox" bind:checked={deletableOnly} /> Can be deleted here</label>
            {#if deleted.length}
              <label class="check"><input type="checkbox" bind:checked={hideRemoved} /> Hide removed</label>
            {/if}
          </div>
          {#if filtering}
            <p class="muted showing">
              {shown.length
                ? `Showing ${shown.length} of ${analysis.recommendations.length}`
                : 'Nothing matches these filters.'}
              <button class="link" onclick={clearFilters}>Clear filters</button>
            </p>
          {/if}
        </div>

        <ol class="recs">
          {#each shown as rec (rec.node)}
            {@const removed = gone(rec)}
            <li
              class="rec"
              class:removed
              animate:flip={{ duration: prefersReducedMotion.current ? 0 : 240 }}
              in:fade={{ duration: prefersReducedMotion.current ? 0 : 160 }}
            >
              <div class="top">
                <span class="risk {rec.risk}">{RISK[rec.risk]}</span>
                <strong class="title">{rec.title}</strong>
                <span class="size">{bytes(rec.size)}</span>
              </div>
              <p class="path" title={rec.path}>{rec.path}</p>
              <p class="meta">
                {ACTION[rec.action]} · {CATEGORY[rec.category]}
                {#if rec.kind === ipc.Kind.Dir}· {count(rec.items)} items{/if}
                {#if rec.age_days !== null}· {age(rec.age_days)}{/if}
                · <span class="confidence {rec.confidence}" title="How sure the model says it is about what this is and what removing it does">{CONFIDENCE[rec.confidence]}</span>
              </p>
              <p class="reason">{rec.reason}</p>
              {#if rec.impact}<p class="impact"><span class="muted">If removed:</span> {rec.impact}</p>{/if}
              {#if rec.how_to}<p class="how">{rec.how_to}</p>{/if}
              {#if removed}
                <p class="done">Moved to the Recycle Bin.</p>
              {:else}
                <div class="actions">
                  <button class="btn small" onclick={() => onshow(rec.kind === ipc.Kind.Dir ? rec.node : rec.parent)}>
                    Show in treemap
                  </button>
                  <button class="btn small" onclick={() => onreveal(rec.node)}>Reveal in {manager}</button>
                  {#if deletable(rec)}
                    <button class="btn small danger" onclick={() => ondelete(asItem(rec))}>Move to Recycle Bin…</button>
                  {/if}
                </div>
              {/if}
            </li>
          {/each}
        </ol>

        {#if analysis.tips.length}
          <section class="tips">
            <h3>Also worth trying</h3>
            <ul>
              {#each analysis.tips as tip}<li>{tip}</li>{/each}
            </ul>
          </section>
        {/if}

        <p class="foot muted">
          {analysis.model} · saw {count(analysis.candidates)} items.
          {#if usage && usage.cost !== null}
            This answer cost <strong>{dollars(usage.cost)}</strong> · {tokens(usage)}.
          {:else if analysis.source === 'claude'}
            It counts towards your Claude usage{#if usage}&nbsp;· {tokens(usage)}{/if}.
          {:else}
            OpenRouter didn't report what this answer cost.
          {/if}
          A model can be wrong: check each item before deleting, and nothing is deleted without your confirmation.
        </p>
      {:else if !error}
        <div class="intro">
          <p>
            Ask {source === 'claude' ? 'Claude' : 'a model on OpenRouter'} where the space goes and what could be cleaned
            up: caches, temporary files, build output, old installers and other leftovers.
          </p>
          <p class="muted">
            It sees the names, sizes and ages of the largest items, what kinds of file each folder holds and its
            biggest entries, never file contents. Nothing is deleted unless you confirm it.
          </p>
        </div>
      {/if}

      <div class="run">
        {#if settings?.has_key || claude?.usable}
          <div class="who">
            <Segments label="Who gives the advice" options={SOURCES} value={source} onchange={choose} />
          </div>
        {/if}
        {#if !able}
          <button class="btn primary" onclick={onopensettings}>
            {source === 'claude' ? 'Set up Claude Code…' : 'Add your OpenRouter key…'}
          </button>
        {:else}
          <button class="btn primary" onclick={analyze} disabled={!ready}>
            {analysis ? 'Ask again' : 'Ask for advice'}
          </button>
          <button class="link" onclick={() => openPreview(false)} disabled={!ready}>Preview what's sent</button>
        {/if}
        {#if !ready}<p class="muted">Scan a folder or drive first.</p>{/if}
        {#if able}<p class="muted">Model: {modelName}</p>{/if}
      </div>
    {/if}
  </div>
</aside>

<dialog class="sheet" bind:this={sheet}>
  {#if consenting}
    <h2>Send a summary of this scan?</h2>
    <p>
      {#if source === 'claude'}
        To advise you, QuickSpace gives the text below to Claude Code on this computer, which sends it to
        <b>Anthropic</b> with your own sign-in. It counts towards your Claude usage.
      {:else}
        To advise you, QuickSpace sends the text below to <b>{modelName}</b> through <b>OpenRouter</b>.
      {/if}
      It holds folder and file <b>names</b>, sizes and ages, plus what kinds of file each folder holds
      and its biggest entries, never file contents. Your account name and any email addresses are replaced.
    </p>
  {:else}
    <h2>What an analysis sends</h2>
  {/if}
  <p class="note">
    {source === 'claude'
      ? 'Claude gets no tools and none of your files. What Anthropic keeps follows your Claude account’s privacy settings.'
      : 'Requests are limited to providers that say they neither keep nor train on prompts.'}
  </p>
  {#if previewError}
    <p class="error">{previewError}</p>
  {:else if !preview}
    <p class="note">Preparing…</p>
  {:else}
    <pre>{preview.payload}</pre>
    <p class="note">{count(preview.candidates)} items · about {count(preview.approx_tokens)} tokens</p>
  {/if}
  <div class="sheet-actions">
    <button class="btn" onclick={() => sheet?.close()} disabled={agreeing}>{consenting ? 'Cancel' : 'Close'}</button>
    {#if consenting}
      <button class="btn primary" onclick={agree} disabled={!preview || agreeing}>Send, and don't ask again</button>
    {/if}
  </div>
</dialog>

<style>
  .advisor {
    display: flex;
    flex-direction: column;
    width: 400px;
    min-width: 0;
    border-left: 1px solid var(--line);
    background: var(--panel);
  }
  header {
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 8px 10px 8px 14px;
    border-bottom: 1px solid var(--line);
  }
  h2 {
    flex: 1;
    margin: 0;
    font-size: 14px;
    font-weight: 600;
  }
  h3 {
    margin: 0 0 4px;
    font-size: 12px;
    color: var(--muted);
  }
  .body {
    flex: 1;
    min-height: 0;
    padding: 12px 14px 16px;
    overflow-y: auto;
  }
  p {
    margin: 0 0 8px;
  }
  .muted,
  .note {
    color: var(--muted);
    font-size: 12px;
  }
  .error {
    color: var(--danger);
  }
  .who {
    flex-basis: 100%;
  }
  .partial {
    color: var(--caution);
    font-size: 12px;
  }
  .center {
    display: grid;
    justify-items: center;
    gap: 2px;
    padding-top: 60px;
    text-align: center;
  }
  .spinner {
    width: 26px;
    height: 26px;
    margin: 0 0 10px;
    border: 3px solid var(--line);
    border-top-color: var(--accent);
    border-radius: 50%;
    animation: spin 0.9s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .spinner {
      animation-duration: 3s;
    }
  }
  .summary {
    margin-bottom: 12px;
  }
  .big {
    margin-top: 6px;
    font-size: 14px;
  }
  .big strong {
    color: var(--accent);
    font-variant-numeric: tabular-nums;
  }
  .freed {
    color: var(--accent);
  }
  .filters {
    display: grid;
    gap: 6px;
    margin-bottom: 10px;
    padding-bottom: 10px;
    border-bottom: 1px solid var(--line);
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 12px;
  }
  .check {
    font-size: 12px;
    cursor: pointer;
  }
  .check input {
    margin: 0;
    accent-color: var(--accent);
  }
  .chips {
    gap: 5px;
  }
  /* Two classes, so these beat the .risk badge's border and shape. */
  .risk.chip {
    padding: 1px 8px;
    border-radius: 10px;
    border-color: var(--line);
    background: none;
  }
  .risk.chip:hover:not(:disabled) {
    background: var(--hover);
  }
  .risk.chip.on {
    border-color: currentColor;
    background: var(--chosen);
  }
  /* Once some are picked, the rest read as hidden. */
  .chips.picking .chip:not(.on) {
    opacity: 0.5;
  }
  .chip .n {
    color: var(--muted);
  }
  .showing {
    margin: 0;
  }
  .recs {
    display: grid;
    gap: 8px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .rec {
    padding: 10px 12px;
    border: 1px solid var(--line);
    border-radius: 10px;
    background: var(--bg);
  }
  .rec.removed {
    opacity: 0.55;
  }
  .top {
    display: flex;
    align-items: baseline;
    gap: 8px;
  }
  .title {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .size {
    font-variant-numeric: tabular-nums;
    color: var(--muted);
    white-space: nowrap;
  }
  .risk {
    padding: 0 6px;
    border-radius: 8px;
    border: 1px solid currentColor;
    font-size: 11px;
    white-space: nowrap;
  }
  .risk.safe {
    color: var(--ok);
  }
  .risk.low {
    color: var(--ok);
  }
  .risk.medium {
    color: var(--caution);
  }
  .risk.high {
    color: var(--danger);
  }
  .path {
    margin: 3px 0 0;
    color: var(--muted);
    font-size: 11px;
    overflow-wrap: anywhere;
  }
  .meta {
    margin: 2px 0 6px;
    color: var(--muted);
    font-size: 11px;
  }
  .reason {
    margin-bottom: 4px;
  }
  .impact {
    margin: 0 0 4px;
    font-size: 12px;
  }
  .confidence.low {
    color: var(--caution);
  }
  .how {
    padding: 4px 8px;
    border-left: 2px solid var(--accent);
    background: var(--hover);
    font-size: 12px;
  }
  .done {
    margin: 6px 0 0;
    color: var(--muted);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-top: 6px;
  }
  .tips {
    margin-top: 14px;
  }
  .tips ul {
    margin: 0;
    padding-left: 18px;
  }
  .foot {
    margin: 14px 0 0;
  }
  .foot strong {
    color: var(--text);
    font-variant-numeric: tabular-nums;
  }
  .run {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    margin-top: 14px;
  }
  .run p {
    flex-basis: 100%;
    margin: 0;
  }
  .sheet {
    width: min(680px, calc(100vw - 48px));
    max-height: calc(100vh - 48px);
  }
  .sheet h2 {
    margin-bottom: 10px;
    font-size: 16px;
  }
  .sheet pre {
    max-height: 42vh;
    margin: 8px 0;
    padding: 8px 10px;
    overflow: auto;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--bg);
    font-size: 11px;
    white-space: pre-wrap;
    word-break: break-all;
  }
  .sheet-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 12px;
  }
</style>
