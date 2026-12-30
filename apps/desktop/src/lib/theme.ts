// Light or dark follows the system. The colours are tokens in app.css; what
// draws on a canvas, or outside the page, reads them from here.

import { invoke } from '@tauri-apps/api/core';

const darkQuery = matchMedia('(prefers-color-scheme: dark)');

export const isDark = () => darkQuery.matches;

/** Calls `change` whenever the system switches between light and dark. */
export function onThemeChange(change: () => void): () => void {
  darkQuery.addEventListener('change', change);
  return () => darkQuery.removeEventListener('change', change);
}

/** A colour token's value, for a canvas. */
export const token = (name: string) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();

/** "#121212" as 0 to 255 each. */
export function rgb(hex: string): [number, number, number] {
  const n = parseInt(hex.slice(1, 7), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

/** The canvas's text, in the page's font. */
export const FONT = '"IBM Plex Sans", "Segoe UI", system-ui, sans-serif';

/**
 * Gives the Windows title bar the page's background (src-tauri/src/titlebar.rs),
 * now and whenever the system switches between light and dark.
 */
export function followTitleBar() {
  const tint = () =>
    void invoke('tint_title_bar', { color: rgb(token('--bg')) }).catch((e) =>
      console.warn("Couldn't colour the title bar:", e),
    );
  tint();
  onThemeChange(tint);
}
