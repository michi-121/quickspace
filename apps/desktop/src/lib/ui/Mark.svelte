<!-- The app icon (`app-icon.svg`), drawn to the edge of its tile. Dark in both looks, like the icon. -->
<script lang="ts">
  let { size = 24 }: { size?: number } = $props();
</script>

<svg width={size} height={size} viewBox="8 8 240 240" fill="none" stroke-linecap="round" stroke-linejoin="round" role="img" aria-label="QuickSpace">
  <rect x="8" y="8" width="240" height="240" rx="56" fill="#201B20" />
  <rect x="11" y="11" width="234" height="234" rx="53" stroke="#3D343C" stroke-width="6" />
  <path stroke="#E8E0E6" stroke-width="18" d="M116 62A70 70 0 1 0 194 140H128A12 12 0 0 1 116 128Z" />
  <path stroke="#9A7890" stroke-width="18" d="M150 56A62 62 0 0 1 200 106H150Z" />
</svg>

<style>
  svg {
    flex: none;
    display: block;
  }
</style>
