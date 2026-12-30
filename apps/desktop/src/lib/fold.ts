import { cubicOut } from 'svelte/easing';
import { slide } from 'svelte/transition';

/** Opens and closes by its height, as in the other apps; at once with less motion. */
export const fold = (node: Element) =>
  slide(node, { duration: matchMedia('(prefers-reduced-motion: reduce)').matches ? 0 : 220, easing: cubicOut });
