<script lang="ts">
  import * as ipc from '../ipc';
  import { count } from '../format';
  import Picker from '../ui/Picker.svelte';
  import Segments from '../ui/Segments.svelte';
  import Switch from '../ui/Switch.svelte';
  import { COLOR_MODES } from '../treemap/renderer';
  import { RELEASES } from '../releases';
  import Changes from '../Changes.svelte';
  import { parseGroups } from '../changelog';
  import { fold } from '../fold';
  import { fits, wordsOf } from '../find';
  import Icon from '../ui/Icon.svelte';
  import type { Snippet } from 'svelte';

  interface Props {
    settings: ipc.AdvisorSettings | null;
    claude: ipc.ClaudeStatus | null;
    /** The saved settings changed; the owner reloads them. */
    onchange: () => void;
    /** Look for Claude Code again. */
    onlook: () => Promise<void>;
    /** Saves a general setting and puts it to use. */
    ongeneral: (update: Parameters<typeof ipc.advisorSave>[0]) => Promise<void>;
    /** What the last update check found; null before the first. */
    update: ipc.UpdateInfo | null;
    /** Checks now; rejects with a sentence. */
    oncheck: () => Promise<void>;
  }
  let { settings, claude, onchange, onlook, ongeneral, update, oncheck }: Props = $props();

  type Tab = 'general' | 'treemap' | 'advice' | 'privacy';
  /** Laid out as in Prep and the other apps: tabs, and a search across all of them. */
  const TABS: [Tab, string][] = [
    ['general', 'General'],
    ['treemap', 'Treemap'],
    ['advice', 'AI advice'],
    ['privacy', 'Privacy'],
  ];
  let tab = $state<Tab>('general');
  let query = $state('');
  let words = $derived(wordsOf(query));
  /** What each section is found by, next to the words on its rows. */
  let shows = $derived((on: Tab, ...texts: string[]) => (words.length ? fits(words, on, ...texts) : tab === on));
  let checking = $state(false);
  let updateError = $state('');
  let updateNotes = $derived(
    update?.newer
      ? update.missed
          .map((m) => ({ version: m.version, date: '', groups: parseGroups(m.notes) }))
          .filter((e) => e.groups.length > 0)
      : [],
  );

  async function check() {
    checking = true;
    updateError = '';
    try {
      await oncheck();
    } catch (e) {
      updateError = String(e);
    }
    checking = false;
  }

  /** Percent downloaded while an update installs (-1: size unknown); null otherwise. */
  let installing = $state<number | null>(null);

  async function install() {
    updateError = '';
    installing = -1;
    try {
      await ipc.installUpdate((percent) => (installing = percent));
    } catch (e) {
      updateError = String(e);
    }
    installing = null;
  }

  async function download() {
    updateError = '';
    try {
      await ipc.openDownloadPage();
    } catch (e) {
      updateError = String(e);
    }
  }

  async function general(update: Parameters<typeof ipc.advisorSave>[0]) {
    saveError = '';
    try {
      await ongeneral(update);
    } catch (e) {
      saveError = String(e);
    }
  }

  let source = $derived(ipc.sourceOf(settings, claude));
  let looking = $state(false);
  let saveError = $state('');

  async function save(update: Parameters<typeof ipc.advisorSave>[0]) {
    saveError = '';
    try {
      await ipc.advisorSave(update);
      onchange();
    } catch (e) {
      saveError = String(e);
    }
  }

  async function look() {
    looking = true;
    await onlook();
    looking = false;
  }

  /** The API settings decide which sign-in Claude Code reports, so it is asked again. */
  async function chooseEnv(use: boolean) {
    await save({ claude_env: use });
    look();
  }

  function account(c: ipc.ClaudeStatus): string {
    if (c.signed_in === null) return 'sign-in not known';
    if (c.auth_method === 'claude.ai') return c.plan ? `subscription (${c.plan})` : 'subscription';
    return c.auth_method === 'api_key' ? 'API key' : 'signed in';
  }

  let dialog = $state.raw<HTMLDialogElement | null>(null);
  let keyText = $state('');
  let busy = $state(false);
  let keyStatus = $state.raw<{ ok: boolean; text: string } | null>(null);
  let modelText = $state('');
  let models = $state.raw<ipc.ModelInfo[]>([]);
  let modelsNote = $state('');
  let modelStatus = $state('');

  let chosen = $derived(models.find((m) => m.id === modelText.trim()));

  export function open(on: Tab) {
    tab = on;
    query = '';
    [saveError, updateError] = ['', ''];
    keyText = '';
    keyStatus = null;
    modelStatus = '';
    modelText = settings?.model ?? '';
    try {
      dialog?.showModal();
    } catch {
      // Already open.
    }
    if (on === 'advice') loadModels(false);
  }

  function show(next: Tab) {
    tab = next;
    query = '';
    if (next === 'advice' && !models.length) loadModels(false);
  }

  /** The search reaches the advice settings too, so they need their model list. */
  function find() {
    if (words.length && !models.length && !modelsNote) loadModels(false);
  }

  function step(e: KeyboardEvent) {
    const by = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
    if (!by) return;
    e.preventDefault();
    const next = (TABS.findIndex(([id]) => id === tab) + by + TABS.length) % TABS.length;
    show(TABS[next][0]);
    (e.currentTarget as HTMLElement).querySelectorAll<HTMLElement>('[role=tab]')[next]?.focus();
  }

  async function loadModels(refresh: boolean) {
    modelsNote = 'Loading models…';
    try {
      models = await ipc.advisorModels(refresh);
      modelsNote = '';
    } catch (e) {
      // The field still takes a model id typed by hand.
      modelsNote = `Couldn't load the model list (${e}). You can still type a model id.`;
    }
  }

  const dollars = (n: number) => `$${n.toFixed(n < 1 ? 3 : 2)}`;

  function describe(check: ipc.KeyCheck): string {
    if (!check.verified) return `Saved, but not checked: ${check.note ?? 'OpenRouter could not be reached.'}`;
    const parts = ['Key accepted'];
    if (check.label) parts[0] += ` (${check.label})`;
    if (check.usage !== null) {
      parts.push(`${dollars(check.usage)} used${check.limit !== null ? ` of ${dollars(check.limit)}` : ''}`);
    }
    if (check.is_free_tier) parts.push('free tier: some models need credits');
    return parts.join(' · ');
  }

  async function saveKey() {
    if (!keyText.trim() || busy) return;
    busy = true;
    keyStatus = null;
    try {
      const check = await ipc.advisorSetKey(keyText);
      keyText = '';
      keyStatus = { ok: true, text: describe(check) };
      onchange();
    } catch (e) {
      keyStatus = { ok: false, text: String(e) };
    }
    busy = false;
  }

  async function testKey() {
    if (busy) return;
    busy = true;
    keyStatus = null;
    try {
      const check = await ipc.advisorCheckKey();
      keyStatus = { ok: check.verified, text: describe(check) };
    } catch (e) {
      keyStatus = { ok: false, text: String(e) };
    }
    busy = false;
  }

  async function removeKey() {
    if (busy) return;
    busy = true;
    try {
      await ipc.advisorClearKey();
      keyStatus = { ok: true, text: 'Key removed.' };
      onchange();
    } catch (e) {
      keyStatus = { ok: false, text: String(e) };
    }
    busy = false;
  }

  async function saveModel(id: string) {
    modelText = id;
    try {
      await ipc.advisorSave({ model: modelText });
      modelStatus = 'Saved.';
      onchange();
    } catch (e) {
      modelStatus = String(e);
    }
  }


</script>

{#snippet row(label: string, hint: string, control: Snippet)}
  <div class="set-row">
    <div class="words">
      <div>{label}</div>
      {#if hint}<div class="note">{hint}</div>{/if}
    </div>
    <div class="control">{@render control()}</div>
  </div>
{/snippet}

{#snippet lookControl()}
  <Segments
    label="Appearance"
    options={[
      { id: 'system', label: 'System' },
      { id: 'light', label: 'Light' },
      { id: 'dark', label: 'Dark' },
    ] as const}
    value={settings?.look ?? null}
    onchange={(look) => general({ look })}
  />
{/snippet}
{#snippet openControl()}
  <Segments
    label="When QuickSpace opens"
    options={[
      { id: 'start', label: 'Start screen' },
      { id: 'rescan', label: 'Last place' },
    ] as const}
    value={settings ? (settings.rescan ? 'rescan' : 'start') : null}
    onchange={(id) => general({ rescan: id === 'rescan' })}
  />
{/snippet}
{#snippet autoControl()}
  <Switch
    label="Check for updates"
    on={settings?.check_updates ?? false}
    disabled={!settings}
    onchange={(check_updates) => general({ check_updates })}
  />
{/snippet}
{#snippet versionControl()}
  <div class="buttons">
    <button type="button" class="btn small" disabled={checking || installing !== null} onclick={check}>{checking ? 'Checking…' : 'Check now'}</button>
    {#if update?.newer}
      {#if update.installs}
        <button type="button" class="btn small" title="The download page, to install it yourself" onclick={download}>Download</button>
        <button type="button" class="btn small primary" disabled={installing !== null} onclick={install}
          >{ipc.installLabel(update.latest, installing)}</button
        >
      {:else}
        <button type="button" class="btn small primary" onclick={download}>Download {update.latest}</button>
      {/if}
    {/if}
  </div>
{/snippet}
{#snippet coloursControl()}
  <Segments label="Colour tiles" options={COLOR_MODES} value={settings?.colours ?? null} onchange={(colours) => general({ colours })} />
{/snippet}
{#snippet detailControl()}
  <Segments
    label="Folders deep"
    options={['1', '2', '3', '4', '5', '6', '8', '10'].map((id) => ({ id, label: id }))}
    value={settings ? String(settings.detail) : null}
    onchange={(id) => general({ detail: Number(id) })}
  />
{/snippet}

<dialog class="settings" bind:this={dialog}>
  <header>
    <h2>Settings</h2>
    <button type="button" class="icon-btn" aria-label="Close" title="Close (Esc)" onclick={() => dialog?.close()}><Icon name="close" /></button>
  </header>
  <div class="head">
    <!-- svelte-ignore a11y_interactive_supports_focus -->
    <div class="tabs" role="tablist" aria-label="Settings" onkeydown={step}>
      {#each TABS as [id, label] (id)}
        <button
          type="button"
          role="tab"
          class="no-press"
          aria-selected={tab === id && !words.length}
          tabindex={tab === id ? 0 : -1}
          onclick={() => show(id)}>{label}</button
        >
      {/each}
    </div>
    <input
      class="field find"
      type="search"
      placeholder="Find a setting"
      aria-label="Find a setting"
      autocomplete="off"
      spellcheck="false"
      maxlength="100"
      bind:value={query}
      oninput={find}
      onkeydown={(e) => {
        // First it empties the field; only then it closes the dialog.
        if (e.key !== 'Escape' || !query) return;
        e.preventDefault();
        query = '';
      }}
    />
  </div>

  {#key words.length ? 'found' : tab}
  <div class="body fx-appear">
  {#if saveError}<p class="bad" role="alert">{saveError}</p>{/if}
  {#if shows('general', 'look appearance theme light dark system colour')}
    <section>
      <h3>Look</h3>
      {@render row('Theme', '', lookControl)}
    </section>
  {/if}
  {#if shows('general', 'start opens last place rescan scan again version update install download github release history changelog what’s new')}
    <section>
      <h3>System</h3>
      {@render row(
        'When QuickSpace opens',
        settings?.rescan
          ? settings.last_scan
            ? `Scans the last place again. Next time: ${settings.last_scan}`
            : 'Scans the last place again, from your next scan on.'
          : 'Shows the start screen.',
        openControl,
      )}
      {@render row(
        'Check for updates',
        'Asks GitHub for the newest version twice a day. Nothing is downloaded until you say so.',
        autoControl,
      )}
      {@render row(
        `Version ${settings?.version ?? ''}`,
        update ? (update.newer ? `Version ${update.latest} is available.` : 'You have the newest version.') : 'Not checked yet.',
        versionControl,
      )}
      {#if updateError}<p class="bad" role="alert">{updateError}</p>{/if}
      {#if updateNotes.length}
        <div class="notes">
          <h3>What’s new in {update?.latest}</h3>
          <Changes entries={updateNotes} />
          <p class="note">{update?.installs
              ? 'Install downloads it, checks its signature, installs it and restarts QuickSpace. Windows may ask for your permission. Your settings stay.'
              : 'The button opens the download page. Install it over this version; your settings stay.'}</p>
        </div>
      {/if}
      <div class="history">
        <div>Release history</div>
        <div class="note">What each version brought, newest first.</div>
        <div class="releases"><Changes entries={RELEASES} installed={settings?.version ?? ''} /></div>
      </div>
    </section>
  {/if}
  {#if shows('treemap', 'colour tiles folders deep detail type size')}
    <section>
      <h3>How it starts</h3>
      {@render row('Colour tiles', '', coloursControl)}
      {@render row('Folders deep', '', detailControl)}
      <p class="note">The buttons above the picture change it for the moment.</p>
    </section>
  {/if}
  {#if shows('advice', 'ai claude code subscription openrouter api key model sonnet opus sign in')}
  <section>
    <h3>Who gives the advice</h3>
    <Segments
      label="Who gives the advice"
      options={[
        { id: 'claude', label: 'Claude Code' },
        { id: 'open_router', label: 'OpenRouter' },
      ] as const}
      value={source}
      onchange={(id) => save({ source: id })}
    />
    <p class="note">Your Claude subscription through Claude Code on this computer, or your own OpenRouter key.</p>
  </section>

  {#if source === 'claude'}
    <section>
      <h3>Claude Code</h3>
      {#if claude === null || looking}
        <p class="note">Looking for Claude Code…</p>
      {:else}
        {#if !claude.usable}
          <p class="bad">{claude.problem ?? 'Claude Code was not found on this computer.'}</p>
          {#if !claude.path}
            <p class="note">Install it from claude.com/claude-code, then sign in once in a terminal with “claude”.</p>
          {/if}
        {:else if claude.signed_in === false}
          <p class="bad">Claude Code is not signed in. Open a terminal, run “claude” and type “/login”.</p>
        {:else}
          <p class="saved">Version {claude.version} · {account(claude)}</p>
        {/if}
        {#if claude.env_names.length}
          <p class="note">
            This computer has API settings for Claude ({claude.env_names.join(', ')}). Using them can cost money for
            each answer; without them, Claude Code uses its other sign-in.
          </p>
          <div class="row">
            <Segments
              label="API settings on this computer"
              options={[
                { id: 'no', label: 'Don’t use them' },
                { id: 'yes', label: 'Use them' },
              ] as const}
              value={settings?.claude_env == null ? null : settings.claude_env ? 'yes' : 'no'}
              onchange={(id) => chooseEnv(id === 'yes')}
            />
          </div>
        {/if}
        {#if !ipc.claudeReady(settings, claude)}
          <div class="row"><button type="button" class="btn small" onclick={look}>Check again</button></div>
        {/if}
      {/if}
    </section>
    <section>
      <h3>Model</h3>
      <Segments
        label="Claude model"
        options={(settings?.claude_models ?? []).map((id) => ({ id, label: ipc.CLAUDE_MODELS[id] ?? id }))}
        value={settings?.claude_model ?? null}
        onchange={(id) => save({ claude_model: id })}
      />
      <p class="note">Sonnet is quick and enough for most scans. Opus uses more of your Claude usage.</p>
    </section>
  {:else}
  <section>
    <h3>OpenRouter API key</h3>
    {#if settings?.has_key}
      <p class="saved">
        A key ending {settings.key_hint} is saved in {settings.storage}.
      </p>
    {:else}
      <p class="note">
        Advice comes from a model on <b>openrouter.ai</b>. Create a key there (openrouter.ai/keys), add a few
        credits, and paste it below. An analysis usually costs a few cents or less; the panel shows what each one
        cost.
      </p>
    {/if}
    <form
      onsubmit={(e) => {
        e.preventDefault();
        saveKey();
      }}
    >
      <input
        class="field"
        type="password"
        bind:value={keyText}
        placeholder={settings?.has_key ? 'Paste a new key to replace it' : 'sk-or-v1-…'}
        autocomplete="off"
        spellcheck="false"
        aria-label="OpenRouter API key"
      />
      <button type="submit" class="btn primary" disabled={!keyText.trim() || busy}>
        {busy ? 'Checking…' : settings?.has_key ? 'Replace key' : 'Save key'}
      </button>
    </form>
    {#if settings?.has_key}
      <div class="row">
        <button type="button" class="btn small" onclick={testKey} disabled={busy}>Test key</button>
        <button type="button" class="btn small" onclick={removeKey} disabled={busy}>Remove key</button>
      </div>
    {/if}
    {#if keyStatus}
      <p class:ok={keyStatus.ok} class:bad={!keyStatus.ok} role="status">{keyStatus.text}</p>
    {/if}
    <p class="note">
      The key is kept in your system's credential store, not in a file, and only QuickSpace's own process ever
      sends it, to openrouter.ai.
    </p>
  </section>

  <section>
    <h3>Model</h3>
    <div class="row grow">
      <div class="model">
        <Picker
          label="Model"
          search
          options={models.map((m) => ({ id: m.id, label: m.name, detail: `$${m.completion_per_m.toFixed(2)}` }))}
          value={modelText}
          onchange={saveModel}
          placeholder={settings?.default_model}
        />
      </div>
      <button type="button" class="btn" onclick={() => saveModel(settings?.default_model ?? '')} disabled={modelText.trim() === settings?.default_model}>
        Use default
      </button>
    </div>
    {#if chosen}
      <p class="note">
        {chosen.id} · {count(Math.round(chosen.context / 1000))}K context · ${chosen.prompt_per_m.toFixed(2)} in /
        ${chosen.completion_per_m.toFixed(2)} out per million tokens
      </p>
    {:else if models.length && modelText.trim()}
      <p class="bad">
        Not in OpenRouter's list of models that can return a structured answer. The analysis will probably fail.
      </p>
    {/if}
    {#if modelsNote}<p class="note">{modelsNote}</p>{/if}
    {#if modelStatus}<p class="ok" role="status">{modelStatus}</p>{/if}
    <p class="note">
      The default is a fast, inexpensive model with a very large context window. Any model that supports
      structured outputs works. QuickSpace asks it to think briefly, so that its room goes into the answer.
    </p>
  </section>
  {/if}

  {/if}
  {#if shows('privacy', 'data sent names sizes anthropic openrouter key')}
  <section>
    <h3>What an analysis sends</h3>
    <p class="note">
      {#if source === 'claude'}
        Claude Code sends the text to Anthropic with your own sign-in. It gets no tools and none of your files.
      {:else}
        OpenRouter only uses providers that say they neither keep nor train on prompts. A few models are only
        offered by providers that do, and those can't be used here.
      {/if}
    </p>
    <p class="note">
      An analysis sends folder and file names, sizes and ages, never file contents. Your account name and email
      addresses are replaced first. "Preview what's sent" in the AI panel shows the exact text.
    </p>
  </section>
  {/if}
  <p class="none" role="status">No setting found for “{query.trim()}”.</p>
  </div>
  {/key}
</dialog>

<style>
  .settings {
    width: min(680px, calc(100vw - 48px));
    height: min(620px, calc(100vh - 48px));
    padding: 0;
    overflow: hidden;
  }
  .settings[open] {
    display: flex;
    flex-direction: column;
  }
  header,
  .head {
    display: flex;
    flex: none;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    margin: 0 20px;
  }
  header {
    padding-top: 14px;
  }
  header h2 {
    margin: 0;
  }
  .head {
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 6px 20px;
    border-bottom: 1px solid var(--line);
  }
  .tabs {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 18px;
  }
  .tabs button {
    position: relative;
    margin-bottom: -1px;
    padding: 8px 1px 10px;
    border: none;
    background: none;
    color: var(--muted);
    font-size: 13.5px;
    font-weight: 500;
    cursor: pointer;
  }
  .tabs button:hover,
  .tabs button[aria-selected='true'] {
    color: var(--text);
  }
  /* Drawn from its middle when the tab is opened. */
  .tabs button::after {
    content: '';
    position: absolute;
    inset: auto 0 0;
    height: 2px;
    background: var(--text);
    scale: 0 1;
    transition: scale 0.26s var(--ease-out);
  }
  .tabs button[aria-selected='true']::after {
    scale: 1 1;
  }
  .find {
    flex: 0 1 190px;
    min-width: 140px;
    margin-bottom: 6px;
    padding-block: 4px;
    font-size: 13px;
  }
  .body {
    flex: 1;
    min-height: 0;
    padding: 0 20px 20px;
    overflow-y: auto;
    /* Also on short tabs, or the rows move sideways between tabs. */
    scrollbar-gutter: stable;
  }
  .set-row {
    display: flex;
    align-items: center;
    gap: 18px;
    padding: 9px 0;
  }
  .set-row + .set-row {
    border-top: 1px solid var(--line);
  }
  .words {
    flex: 1;
    min-width: 0;
  }
  .control {
    flex: none;
  }
  .history {
    padding: 9px 0;
    border-top: 1px solid var(--line);
  }
  .releases {
    max-height: 260px;
    margin-top: 4px;
    padding-right: 6px;
    overflow-y: auto;
  }
  .buttons {
    display: flex;
    gap: 6px;
  }
  .notes {
    margin: 2px 0 10px;
    padding: 12px 14px;
    border: 1px solid var(--line);
    border-radius: 10px;
  }
  .none {
    display: none;
    padding: 40px 0;
    color: var(--muted);
    text-align: center;
  }
  .body:not(:has(section)) .none {
    display: block;
  }
  h3 {
    margin: 0 0 8px;
    font-size: 13px;
    font-weight: 600;
  }
  section {
    padding: 14px 0;
  }
  section + section {
    border-top: 1px solid var(--line);
  }
  p {
    margin: 6px 0 0;
  }
  .note {
    color: var(--muted);
    font-size: 12px;
  }
  .saved {
    margin: 0 0 8px;
  }
  .ok {
    color: var(--ok);
  }
  .bad {
    color: var(--danger);
  }
  form,
  .row {
    display: flex;
    gap: 6px;
    margin-top: 8px;
  }
  .row.grow {
    margin-top: 0;
  }
  .model,
  form .field {
    flex: 1;
    min-width: 0;
  }
</style>
