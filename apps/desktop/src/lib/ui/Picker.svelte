<!--
  A choice from a list, in the app's own look: a button that opens the list, or
  with `search` a field to type in that narrows it down. A long list draws only
  its first rows; typing gets to the rest.
-->
<script lang="ts" module>
  export interface Option {
    id: string;
    label: string;
    /** Smaller, after the label. */
    detail?: string;
  }
  const DRAWN = 60;
</script>

<script lang="ts">
  import { tick } from 'svelte';
  import Icon from './Icon.svelte';

  interface Props {
    label: string;
    options: readonly Option[];
    value: string;
    onchange: (id: string) => void;
    /** Type to narrow the list down; anything typed can also be taken as it is. */
    search?: boolean;
    placeholder?: string;
  }
  let { label, options, value, onchange, search = false, placeholder }: Props = $props();

  const uid = $props.id();
  let open = $state(false);
  let up = $state(false);
  let typed = $state('');
  let at = $state(0);
  let box: HTMLDivElement;
  let list = $state.raw<HTMLElement | null>(null);

  let chosen = $derived(options.find((o) => o.id === value));
  let matches = $derived.by(() => {
    const words = search ? typed.toLowerCase().split(/\s+/).filter(Boolean) : [];
    if (!words.length) return options;
    return options.filter((o) => {
      const text = `${o.label} ${o.id}`.toLowerCase();
      return words.every((w) => text.includes(w));
    });
  });
  let drawn = $derived(matches.slice(0, DRAWN));

  async function show() {
    if (open) return;
    typed = '';
    at = Math.max(0, options.findIndex((o) => o.id === value));
    if (at >= DRAWN) at = 0;
    const r = box.getBoundingClientRect();
    up = r.bottom + 280 > innerHeight && r.top > innerHeight - r.bottom;
    open = true;
    await tick();
    reveal();
  }

  function pick(id: string) {
    open = false;
    if (id !== value) onchange(id);
  }

  const reveal = () => list?.querySelector('[data-at="true"]')?.scrollIntoView({ block: 'nearest' });

  async function move(to: number) {
    at = Math.min(drawn.length - 1, Math.max(0, to));
    await tick();
    reveal();
  }

  function key(e: KeyboardEvent) {
    if (!open) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        show();
      }
      return;
    }
    if (e.key === 'ArrowDown') move(at + 1);
    else if (e.key === 'ArrowUp') move(at - 1);
    else if (e.key === 'Home' && !search) move(0);
    else if (e.key === 'End' && !search) move(drawn.length - 1);
    else if (e.key === 'Enter' || (e.key === ' ' && !search)) {
      if (drawn[at]) pick(drawn[at].id);
      else if (search && typed.trim()) pick(typed.trim());
    } else if (e.key === 'Escape') {
      // Only the list, not the dialog around it.
      open = false;
      e.stopPropagation();
    } else return;
    e.preventDefault();
  }
</script>

<div
  class="picker"
  bind:this={box}
  onfocusout={(e) => {
    if (!box.contains(e.relatedTarget as Node | null)) open = false;
  }}
>
  {#if search}
    <input
      class="field"
      role="combobox"
      aria-label={label}
      aria-expanded={open}
      aria-controls="{uid}-list"
      aria-autocomplete="list"
      aria-activedescendant={open && drawn[at] ? `${uid}-${at}` : undefined}
      spellcheck="false"
      autocomplete="off"
      placeholder={open ? 'Type to search' : placeholder}
      value={open ? typed : (chosen?.label ?? value)}
      onfocus={show}
      onclick={show}
      onkeydown={key}
      oninput={(e) => {
        if (!open) show();
        typed = e.currentTarget.value;
        at = 0;
      }}
    />
  {:else}
    <button
      type="button"
      class="btn small no-press"
      role="combobox"
      aria-label={label}
      aria-expanded={open}
      aria-controls="{uid}-list"
      aria-activedescendant={open ? `${uid}-${at}` : undefined}
      onclick={(e) => {
        e.currentTarget.focus(); // Safari's engine doesn't
        if (open) open = false;
        else show();
      }}
      onkeydown={key}
    >
      <span class="value">{chosen?.label ?? value}</span><Icon name="down" size={12} />
    </button>
  {/if}

  {#if open}
    <!-- The mouse must not take the focus from the field, which closes the list. -->
    <div
      class="list float fx-drop"
      class:up
      class:is-up={up}
      class:wide={search}
      id="{uid}-list"
      role="listbox"
      aria-label={label}
      tabindex="-1"
      bind:this={list}
      onmousedown={(e) => e.preventDefault()}
    >
      {#each drawn as o, i (o.id)}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <div
          id="{uid}-{i}"
          class="option"
          role="option"
          tabindex="-1"
          aria-selected={o.id === value}
          data-at={i === at}
          onclick={() => pick(o.id)}
          onpointermove={() => (at = i)}
        >
          <span class="tick">{#if o.id === value}<Icon name="check" size={13} />{/if}</span>
          <span class="text">{o.label}</span>
          {#if o.detail}<span class="detail">{o.detail}</span>{/if}
        </div>
      {:else}
        <p class="none">{typed.trim() ? `Press Enter to use “${typed.trim()}” as it is.` : 'Nothing to choose from.'}</p>
      {/each}
      {#if matches.length > DRAWN}
        <p class="none">{matches.length - DRAWN} more: type to narrow the list down.</p>
      {/if}
    </div>
  {/if}
</div>

<style>
  .picker {
    position: relative;
    min-width: 0;
  }
  .field {
    box-sizing: border-box;
    width: 100%;
    text-overflow: ellipsis;
  }
  .value {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .btn {
    max-width: 100%;
  }
  .list {
    position: absolute;
    top: calc(100% + 4px);
    left: 0;
    z-index: 10;
    min-width: 100%;
    width: max-content;
    max-width: 320px;
    max-height: 260px;
    padding: 4px;
    box-sizing: border-box;
    overflow-y: auto;
  }
  .list.wide {
    width: 100%;
    max-width: none;
  }
  .list.up {
    top: auto;
    bottom: calc(100% + 4px);
  }
  .option {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 5px 8px 5px 5px;
    border-radius: 6px;
    font-size: 12px;
    cursor: pointer;
  }
  .option[data-at='true'] {
    background: var(--chosen);
  }
  .tick {
    width: 13px;
    color: var(--accent);
  }
  .text {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .detail {
    color: var(--muted);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .none {
    margin: 0;
    padding: 6px 8px;
    color: var(--muted);
    font-size: 12px;
  }
</style>
