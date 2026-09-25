// The maths of zooming the treemap onto a folder, kept apart from the drawing.

/**
 * A folder that already takes up more than 1 / FILLS of the window in both
 * directions is opened as a page of its own instead of zoomed onto again.
 */
export const FILLS = 1.25;

/** What a fitted folder should fill of the room inside the margin, so the layout lands a little under a full fit. */
const AIM = 0.95;

/** The camera: the map magnified by `zoom`, and the part of it in the window, whose top left is `x`, `y` (CSS px). */
export interface Camera {
  zoom: number;
  x: number;
  y: number;
}

export interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** What the treemap asks for when a folder is clicked and there is room to zoom. */
export interface FocusRequest {
  /** The folder whose tile should fill the window. */
  node: number;
  /** A first guess at the zoom; the answer replaces it. */
  zoom: number;
  /** The window at 1x, and the free space to leave around the tile. */
  width: number;
  height: number;
  margin: number;
  /** The folders around it in the frame on screen, so zoomed-into folders that aren't among them can be let go. */
  ancestors: number[];
}

/** Free space left around a folder that fills the window: a few percent, so it doesn't touch the edges. */
export function marginFor(width: number, height: number): number {
  return Math.min(24, Math.max(8, 0.03 * Math.min(width, height)));
}

/**
 * What a click on a folder tile does, given the tile's size on screen (CSS px
 * at the current `zoom`) and the window's: open it as a new page, or zoom
 * onto it, starting the search for the right zoom at `guess`. Null for a tile
 * with no area.
 *
 * It opens when the tile already fills the window, or when zooming can't make
 * it bigger; otherwise a folder is always zoomed onto first.
 */
export function planClick(
  boxW: number,
  boxH: number,
  zoom: number,
  width: number,
  height: number,
  maxZoom: number,
): { open: true } | { open: false; guess: number } | null {
  if (!(boxW > 0 && boxH > 0)) return null;
  if (Math.min(width / boxW, height / boxH) <= FILLS) return { open: true };
  const margin = marginFor(width, height);
  const room = Math.min((width - 2 * margin) / boxW, (height - 2 * margin) / boxH);
  const guess = Math.min(maxZoom, Math.max(1, zoom * room * AIM));
  return Math.abs(guess - zoom) < 0.01 ? { open: true } : { open: false, guess };
}

/** The camera that puts `box`, in the pixels of a map magnified by `zoom`, in the middle of the window. */
export function centreOn(box: Box, zoom: number, width: number, height: number): Camera {
  return { zoom, x: box.x + box.w / 2 - width / 2, y: box.y + box.h / 2 - height / 2 };
}

/**
 * The camera a share `t` (0 to 1) of the way from `a` to `b`. The zoom changes
 * by the same factor per step, and the middle of the window moves through the
 * map in fractions of its size, so a fixed spot of the map doesn't seem to
 * slide while the zoom changes.
 */
export function between(a: Camera, b: Camera, t: number, width: number, height: number): Camera {
  if (t >= 1) return b;
  if (t <= 0) return a;
  const zoom = a.zoom * Math.pow(b.zoom / a.zoom, t);
  const centre = (c: Camera) => [(c.x + width / 2) / (width * c.zoom), (c.y + height / 2) / (height * c.zoom)];
  const [[u0, v0], [u1, v1]] = [centre(a), centre(b)];
  const [u, v] = [u0 + (u1 - u0) * t, v0 + (v1 - v0) * t];
  return { zoom, x: u * width * zoom - width / 2, y: v * height * zoom - height / 2 };
}

/** How long to take: longer for a bigger change of zoom, but always short. */
export function glideMs(a: Camera, b: Camera): number {
  return Math.min(360, 180 + 80 * Math.abs(Math.log(b.zoom / a.zoom)));
}

/** Fast at the start and slow to arrive. */
export const easeOut = (t: number) => 1 - (1 - t) ** 3;
