<script lang="ts">
  import * as ipc from '../ipc';
  import { count } from '../format';
  import Picker from '../ui/Picker.svelte';
  import Mark from '../ui/Mark.svelte';
  import Segments from '../ui/Segments.svelte';
  import { COLOR_MODES } from '../treemap/renderer';
  import WhatsNew from '../WhatsNew.svelte';

  interface Props {
    settings: ipc.AdvisorSettings | null;
    claude: ipc.ClaudeStatus | null;
    /** The saved settings changed; the owner reloads them. */
    onchange: () => void;
    /** Look for Claude Code again. */
    onlook: () => Promise<void>;
    /** Saves a general setting and puts it to use. */
    ongeneral: (update: Parameters<typeof ipc.advisorSave>[0]) => Promise<void>;
  }
  let { settings, claude, onchange, onlook, ongeneral }: Props = $props();

  type Tab = 'general' | 'advice';
  let tab = $state<Tab>('general');
  let news = $state(false);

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
    news = false;
    saveError = '';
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
    if (next === 'advice' && !models.length) loadModels(false);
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

<dialog class="settings" bind:this={dialog}>
  <header>
    <h2>Settings</h2>
    <Segments
      label="Settings for"
      options={[
        { id: 'general', label: 'General' },
        { id: 'advice', label: 'AI advice' },
      ] as const}
      value={tab}
      onchange={show}
    />
  </header>

  {#if tab === 'general'}
    <section class="fx-appear">
      <h3>Appearance</h3>
      <Segments
        label="Appearance"
        options={[
          { id: 'system', label: 'Like the system' },
          { id: 'light', label: 'Light' },
          { id: 'dark', label: 'Dark' },
        ] as const}
        value={settings?.look ?? null}
        onchange={(look) => general({ look })}
      />
    </section>
    <section class="fx-appear">
      <h3>Treemap</h3>
      <div class="line">
        <span>Colour tiles</span>
        <Segments label="Colour tiles" options={COLOR_MODES} value={settings?.colours ?? null} onchange={(colours) => general({ colours })} />
      </div>
      <div class="line">
        <span>Folders deep</span>
        <Segments
          label="Folders deep"
          options={['1', '2', '3', '4', '5', '6', '8', '10'].map((id) => ({ id, label: id }))}
          value={settings ? String(settings.detail) : null}
          onchange={(id) => general({ detail: Number(id) })}
        />
      </div>
      <p class="note">How the treemap starts. The buttons above the picture change it for the moment.</p>
    </section>
    <section class="fx-appear">
      <h3>When QuickSpace opens</h3>
      <Segments
        label="When QuickSpace opens"
        options={[
          { id: 'start', label: 'Show the start screen' },
          { id: 'rescan', label: 'Scan the last place again' },
        ] as const}
        value={settings ? (settings.rescan ? 'rescan' : 'start') : null}
        onchange={(id) => general({ rescan: id === 'rescan' })}
      />
      {#if settings?.rescan}
        <p class="note">{settings.last_scan ? `Next time: ${settings.last_scan}` : 'From your next scan on.'}</p>
      {/if}
      {#if saveError}<p class="bad" role="alert">{saveError}</p>{/if}
    </section>
    <section class="fx-appear">
      <div class="about">
        <Mark size={36} />
        <div>
          <b>QuickSpace {settings?.version ?? ''}</b>
          <button type="button" class="link" aria-expanded={news} onclick={() => (news = !news)}>
            {news ? 'Hide what’s new' : 'What’s new'}
          </button>
        </div>
      </div>
      {#if news}<WhatsNew {settings} always />{/if}
    </section>
  {:else}
  <section class="fx-appear">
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
    {#if saveError}<p class="bad" role="alert">{saveError}</p>{/if}
  </section>

  {#if source === 'claude'}
    <section class="fx-appear">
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
    <section class="fx-appear">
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
  <section class="fx-appear">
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

  <section class="fx-appear">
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

  <section>
    <h3>Privacy</h3>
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

  <div class="actions">
    <button type="button" class="btn primary" onclick={() => dialog?.close()}>Done</button>
  </div>
</dialog>

<style>
  .settings {
    width: min(540px, calc(100vw - 48px));
    max-height: calc(100vh - 48px);
  }
  header,
  .line,
  .about {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }
  header {
    margin-bottom: 14px;
  }
  header h2 {
    margin: 0;
  }
  .line + .line {
    margin-top: 8px;
  }
  .about {
    justify-content: flex-start;
  }
  .about div {
    display: grid;
    justify-items: start;
  }
  h3 {
    margin: 0 0 8px;
    font-size: 13px;
    font-weight: 600;
  }
  section {
    padding: 14px 0;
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
  .actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    /* In sight however long the settings are. */
    position: sticky;
    bottom: -18px;
    margin-bottom: -18px;
    padding: 14px 0 18px;
    background: var(--panel);
    border-top: 1px solid var(--line);
  }
</style>
