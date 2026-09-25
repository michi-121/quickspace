<script lang="ts">
  import * as ipc from '../ipc';
  import { count } from '../format';

  interface Props {
    settings: ipc.AdvisorSettings | null;
    /** The saved settings changed; the owner reloads them. */
    onchange: () => void;
  }
  let { settings, onchange }: Props = $props();

  let dialog = $state.raw<HTMLDialogElement | null>(null);
  let keyText = $state('');
  let busy = $state(false);
  let keyStatus = $state.raw<{ ok: boolean; text: string } | null>(null);
  let modelText = $state('');
  let models = $state.raw<ipc.ModelInfo[]>([]);
  let modelsNote = $state('');
  let modelStatus = $state('');

  let chosen = $derived(models.find((m) => m.id === modelText.trim()));

  export function open() {
    keyText = '';
    keyStatus = null;
    modelStatus = '';
    modelText = settings?.model ?? '';
    try {
      dialog?.showModal();
    } catch {
      // Already open.
    }
    loadModels(false);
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

  async function saveModel() {
    try {
      await ipc.advisorSave({ model: modelText });
      modelStatus = 'Saved.';
      onchange();
    } catch (e) {
      modelStatus = String(e);
    }
  }

  function useDefault() {
    modelText = settings?.default_model ?? '';
    saveModel();
  }

</script>

<dialog class="settings" bind:this={dialog}>
  <h2>AI advice settings</h2>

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
        type="password"
        bind:value={keyText}
        placeholder={settings?.has_key ? 'Paste a new key to replace it' : 'sk-or-v1-…'}
        autocomplete="off"
        spellcheck="false"
        aria-label="OpenRouter API key"
      />
      <button type="submit" class="primary" disabled={!keyText.trim() || busy}>
        {busy ? 'Checking…' : settings?.has_key ? 'Replace key' : 'Save key'}
      </button>
    </form>
    {#if settings?.has_key}
      <div class="row">
        <button type="button" onclick={testKey} disabled={busy}>Test key</button>
        <button type="button" onclick={removeKey} disabled={busy}>Remove key</button>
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
      <input
        list="advisor-models"
        bind:value={modelText}
        onchange={saveModel}
        placeholder={settings?.default_model}
        spellcheck="false"
        aria-label="Model"
      />
      <button type="button" onclick={useDefault} disabled={modelText.trim() === settings?.default_model}>
        Use default
      </button>
    </div>
    <datalist id="advisor-models">
      {#each models as m (m.id)}<option value={m.id}>{m.name}</option>{/each}
    </datalist>
    {#if chosen}
      <p class="note">
        {chosen.name} · {count(Math.round(chosen.context / 1000))}K context · ${chosen.prompt_per_m.toFixed(2)} in /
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
      structured outputs works.
    </p>
  </section>

  <section>
    <h3>Privacy</h3>
    <p class="note">
      OpenRouter only uses providers that say they neither keep nor train on prompts. A few models are only
      offered by providers that do, and those can't be used here.
    </p>
    <p class="note">
      An analysis sends folder and file names, sizes and ages, never file contents. Your account name and email
      addresses are replaced first. "Preview what's sent" in the AI panel shows the exact text.
    </p>
  </section>

  <div class="actions">
    <button type="button" onclick={() => dialog?.close()}>Done</button>
  </div>
</dialog>

<style>
  .settings {
    width: min(540px, calc(100vw - 48px));
    max-height: calc(100vh - 48px);
    padding: 18px 20px 16px;
    border: 1px solid var(--line);
    border-radius: 9px;
    background: var(--panel);
    color: var(--text);
  }
  .settings::backdrop {
    background: #000a;
  }
  h2 {
    margin: 0 0 6px;
    font-size: 15px;
  }
  h3 {
    margin: 0 0 6px;
    font-size: 12px;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    color: var(--muted);
  }
  section {
    padding: 12px 0;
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
    color: var(--accent);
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
  input[type='password'],
  input[list] {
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
    white-space: nowrap;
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
  .actions {
    display: flex;
    justify-content: flex-end;
    margin-top: 6px;
    padding-top: 12px;
    border-top: 1px solid var(--line);
  }
</style>
