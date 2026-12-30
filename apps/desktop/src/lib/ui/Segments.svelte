<!-- One of a few choices, side by side, with a highlight that glides to the chosen one. -->
<script lang="ts" generics="T extends string">
  import { glide } from './glide';

  interface Props {
    label: string;
    options: readonly { id: T; label: string; hint?: string }[];
    /** Null while nothing is chosen. */
    value: T | null;
    onchange: (value: T) => void;
  }
  let { label, options, value, onchange }: Props = $props();

  function key(e: KeyboardEvent) {
    const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
    if (!step) return;
    e.preventDefault();
    const at = options.findIndex((o) => o.id === value);
    const next = (at + step + options.length) % options.length;
    onchange(options[next].id);
    (e.currentTarget as HTMLElement).querySelectorAll<HTMLElement>('[role=radio]')[next]?.focus();
  }
</script>

<!-- svelte-ignore a11y_interactive_supports_focus -->
<div class="segments" role="radiogroup" aria-label={label} onkeydown={key} use:glide={value}>
  {#each options as o, i (o.id)}
    <button
      type="button"
      role="radio"
      class="no-press"
      aria-checked={value === o.id}
      data-on={value === o.id}
      tabindex={value === o.id || (value === null && i === 0) ? 0 : -1}
      title={o.hint}
      onclick={() => onchange(o.id)}>{o.label}</button
    >
  {/each}
</div>

<style>
  .segments {
    position: relative;
    display: inline-flex;
    padding: 2px;
    border-radius: 9px;
    background: var(--panel-2);
  }
  button {
    position: relative;
    padding: 3px 10px;
    border: none;
    border-radius: 7px;
    background: none;
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
    cursor: pointer;
  }
  button:hover,
  button[data-on='true'] {
    color: var(--text);
  }
  .segments :global(.glide) {
    position: absolute;
    top: 0;
    left: 0;
    border-radius: 7px;
    background: var(--panel);
    box-shadow: 0 0 0 1px var(--line);
    pointer-events: none;
    transition:
      translate 0.28s var(--ease-out),
      width 0.28s var(--ease-out);
  }
  @media (prefers-color-scheme: dark) {
    .segments :global(.glide) {
      background: #3a3a3a;
    }
  }
</style>
