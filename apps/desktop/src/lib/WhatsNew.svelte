<!--
  "What's new": on the start screen, once after an update, from the
  CHANGELOG.md built into the app. A first start shows nothing (there is no
  "before" to compare with); it only remembers the version. Whether it was seen
  is the owner's to keep: this goes and comes with the start screen, and forgot.
-->
<script lang="ts">
  import changelog from '../../../../CHANGELOG.md?raw';
  import Changes from './Changes.svelte';
  import { changesSince, parseChangelog } from './changelog';
  import { fold } from './fold';
  import * as ipc from './ipc';

  interface Props {
    settings: ipc.AdvisorSettings | null;
    /** The running version was seen: remember it. */
    onseen?: () => void;
    /** The running version's changes, whether seen or not (in the settings). */
    always?: boolean;
  }
  let { settings, onseen, always = false }: Props = $props();

  const entries = parseChangelog(changelog);
  let news = $derived(
    always
      ? entries.filter((e) => e.version === settings?.version)
      : settings?.last_seen_version
        ? changesSince(entries, settings.last_seen_version, settings.version)
        : [],
  );

  $effect(() => {
    if (!always && settings && !settings.last_seen_version) onseen?.();
  });
</script>

{#if always}
  <Changes entries={news} />
{:else if news.length}
  <section class="news fx-appear" aria-labelledby="news-title" out:fold>
    <header>
      <h2 id="news-title">What's new in {news[0].version}</h2>
      <button type="button" class="btn small" onclick={onseen}>Got it</button>
    </header>
    <div class="body"><Changes entries={news} /></div>
  </section>
{/if}

<style>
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
  .body {
    max-height: 32vh;
    margin-top: 6px;
    overflow-y: auto;
  }
</style>
