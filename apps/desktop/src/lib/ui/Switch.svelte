<!-- On or off. -->
<script lang="ts">
  let { label, on, disabled = false, onchange }: { label: string; on: boolean; disabled?: boolean; onchange: (on: boolean) => void } =
    $props();
</script>

<button type="button" role="switch" class="switch no-press" aria-label={label} aria-checked={on} {disabled} onclick={() => onchange(!on)}
  ><span></span></button
>

<style>
  .switch {
    display: block;
    width: 36px;
    height: 20px;
    padding: 2px;
    border: none;
    border-radius: 10px;
    background: var(--line-strong);
    cursor: pointer;
    transition: background-color 0.18s ease;
  }
  .switch[aria-checked='true'] {
    background: var(--text);
  }
  span {
    display: block;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: var(--panel);
    transition: translate 0.2s var(--ease-out);
  }
  .switch[aria-checked='true'] span {
    translate: 16px 0;
  }
</style>
