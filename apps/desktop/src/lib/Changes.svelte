<!--
  What versions brought, newest first. With one, just its changes; with
  several, the newest open and the rest folded to a line each.
-->
<script lang="ts">
  import { plainLine, type ChangeEntry } from './changelog';
  import { fold } from './fold';
  import Icon from './ui/Icon.svelte';

  let { entries }: { entries: ChangeEntry[] } = $props();

  const TAGS: Record<string, string> = { Added: 'New', Changed: 'Improved' };
  /** Versions whose fold was turned from how it starts. */
  let turned = $state<string[]>([]);
  const isOpen = (version: string, i: number) => (i === 0) !== turned.includes(version);
  const toggle = (version: string) =>
    (turned = turned.includes(version) ? turned.filter((v) => v !== version) : [...turned, version]);
</script>

{#snippet changes(entry: ChangeEntry)}
  {#each entry.groups as group}
    <p class="tag">{TAGS[group.heading] ?? group.heading}</p>
    <ul>
      {#each group.items as item}<li>{plainLine(item)}</li>{/each}
    </ul>
  {/each}
{/snippet}

{#if entries.length === 1}
  {@render changes(entries[0])}
{:else}
  {#each entries as entry, i (entry.version)}
    {@const open = isOpen(entry.version, i)}
    <button type="button" class="version no-press" aria-expanded={open} onclick={() => toggle(entry.version)}>
      <span class="caret" class:open><Icon name="right" size={12} /></span>{entry.version}
    </button>
    {#if open}<div transition:fold><div class="inner">{@render changes(entry)}</div></div>{/if}
  {/each}
{/if}

<style>
  .version {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 0;
    border: none;
    background: none;
    color: var(--text);
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
  }
  .caret {
    color: var(--muted);
    transition: rotate 0.2s var(--ease-out);
  }
  .caret.open {
    rotate: 90deg;
  }
  .inner {
    padding: 0 0 8px 18px;
  }
  .tag {
    margin: 8px 0 2px;
    color: var(--accent);
    font-size: 12px;
    font-weight: 500;
  }
  .tag:first-child {
    margin-top: 2px;
  }
  ul {
    margin: 0;
    padding-left: 18px;
  }
  li {
    margin: 2px 0;
  }
</style>
