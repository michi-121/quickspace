<!--
  The settings cog, the same drawing and turn as in the other apps: one tooth
  (60°) when the pointer comes onto its button, always to the end, so that
  leaving has nothing to undo. The group inside the svg turns, never the svg:
  a box of its own sits on the pixel grid differently, and the cog hopped.
-->
<script lang="ts">
  let { size = 18 }: { size?: number } = $props();
  let turning = $state(false);

  function onButton(svg: SVGSVGElement) {
    const button = svg.closest('button');
    const turn = () => (turning = true);
    button?.addEventListener('pointerenter', turn);
    return { destroy: () => button?.removeEventListener('pointerenter', turn) };
  }
</script>

<svg
  width={size}
  height={size}
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width="1.8"
  stroke-linecap="round"
  stroke-linejoin="round"
  aria-hidden="true"
  use:onButton
>
  <g class:turning onanimationend={() => (turning = false)}>
    <path
      d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"
    />
    <circle cx="12" cy="12" r="3" />
  </g>
</svg>

<style>
  svg {
    display: block;
    flex: none;
  }
  g {
    transform-box: view-box;
    transform-origin: center;
  }
  .turning {
    animation: turn 0.5s cubic-bezier(0.4, 0, 0.2, 1);
  }
  @keyframes turn {
    to {
      transform: rotate(60deg);
    }
  }
</style>
