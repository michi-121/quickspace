<!--
  "What's new": on the start screen, once after an update, from the
  CHANGELOG.md built into the app. A first start shows nothing (there is no
  "before" to compare with); it only remembers the version.
-->
<script lang="ts">
  import changelog from '../../../../CHANGELOG.md?raw';
  import { changesSince, parseChangelog, plainLine } from './changelog';
  import * as ipc from './ipc';

  /** `always`: the running version's changes, whether seen or not (in the settings). */
  let { settings, always = false }: { settings: ipc.AdvisorSettings | null; always?: boolean } = $props();

  let dismissed = $state(false);
  let news = $derived(
    always
      ? parseChangelog(changelog).filter((e) => e.version === settings?.version)
      : settings && settings.last_seen_version && !dismissed
      ? changesSince(parseChangelog(changelog), settings.last_seen_version, settings.version)
      : [],
  );

  const TAGS: Record<string, string> = { Added: 'New', Changed: 'Improved' };

  const remember = (version: string) => ipc.advisorSave({ last_seen_version: version }).catch(() => {});

  $effect(() => {
    if (!always && settings && !settings.last_seen_version) remember(settings.version);
  });

  function dismiss() {
    dismissed = true;
    if (settings) remember(settings.version);
  }
</script>

{#if news.length}
  <section class="news fx-appear" class:plain={always} aria-label="What's new in {news[0].version}">
    {#if !always}
    <header>
      <h2>What's new in {news[0].version}</h2>
      <button type="button" class="btn small" onclick={dismiss}>Got it</button>
    </header>
    {/if}
    <div class="body">
      {#each news as entry (entry.version)}
        {#if news.length > 1}<h3>{entry.version}</h3>{/if}
        {#each entry.groups as group}
          <p class="tag">{TAGS[group.heading] ?? group.heading}</p>
          <ul>
            {#each group.items as item}<li>{plainLine(item)}</li>{/each}
          </ul>
        {/each}
      {/each}
    </div>
  </section>
{/if}

<style>
  .news.plain {
    width: auto;
    margin: 8px 0 0;
    padding: 0;
    border: 0;
    background: none;
  }
  .news {
    box-sizing: border-box;
    width: min(560px, calc(100vw - 48px));
    margin-top: 26px;
    padding: 14px 16px;
    border: 1px solid var(--line);
    border-radius: 14px;
    background: var(--panel);
    color: var(--text);
    text-align: left;
    pointer-events: auto;
  }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }
  h2 {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
  }
  h3 {
    margin: 12px 0 0;
    font-size: 13px;
  }
  .body {
    max-height: 32vh;
    overflow-y: auto;
  }
  .tag {
    margin: 10px 0 2px;
    color: var(--accent);
    font-size: 12px;
    font-weight: 500;
  }
  ul {
    margin: 0;
    padding-left: 18px;
  }
  li {
    margin: 2px 0;
  }
</style>
