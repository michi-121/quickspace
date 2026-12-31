// Typed wrappers for the Rust commands, and the decoder for qs_view frames.
// The frame format is documented on `qs_view::encode`.

import type { ColorMode } from './treemap/renderer';
import { Channel, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export interface View {
  folder: number;
  width: number;
  height: number;
  max_depth?: number;
  /** Ask for file types on folder and merged tiles too (needs a finished scan; costs one pass over the tree the first time). */
  types?: boolean;
  /** Folders zoomed into: drawn open whatever their depth, with the level of detail counted from them. */
  open?: number[];
}

/** Which scanner ran: the NTFS MFT reader or the folder walker, and why. */
export interface ScanEngine {
  method: 'mft' | 'walk';
  /** Why the walker ran instead of the MFT (`qs_scan::Fallback::code`); null if the MFT was never an option. */
  fallback: 'disabled' | 'folder' | 'not_local' | 'not_ntfs' | 'not_elevated' | 'failed' | null;
  /** The same, as a sentence. */
  reason: string | null;
}

export interface ScanProgress {
  files: number;
  dirs: number;
  unreadable: number;
  elapsed_ms: number;
  /** 0 to 1 while reading an MFT, whose tree only appears at the end; absent while walking. */
  fraction?: number;
  engine: ScanEngine;
}

export interface ScanSummary extends ScanProgress {
  nodes: number;
  tree_bytes: number;
}

export interface FrameHeader {
  folder: number;
  width: number;
  height: number;
  tiles: number;
  names: number;
  layout_us: number;
  /** Size on disk of the folder. */
  size: number;
  items: number;
  /** `FLAG_*` bits of the folder. */
  flags: number;
  sep: string;
  path: string;
  /** The type ids that `Frame.types` indexes, in order. */
  types: string[];
  /** [node, name] from the scan root down to the folder. */
  crumbs: [number, string][];
  /** Present on frames sent while scanning. */
  scan?: ScanProgress;
  /** Present on the reply to `focus`: the zoom it settled on and the folder's tile in this frame's pixels. */
  focus?: { zoom: number; x: number; y: number; w: number; h: number };
}

export const Kind = { File: 0, Dir: 1, Link: 2, Other: 3, Rest: 4 } as const;
export const NO_PARENT = 0xffff_ffff;
export const FLAG_READ_ERROR = 1;
/** Still being scanned: the size so far is a lower bound. Rest tiles: some merged folder is. */
export const FLAG_SCANNING = 8;

const MAGIC = 0x3256_5351; // "QSV2" little-endian
/** `Frame.types` value for a tile whose type wasn't worked out. */
export const NO_TYPE = 255;
const utf8 = new TextDecoder();
const align8 = (n: number) => (n + 7) & ~7;

export class Frame {
  readonly header: FrameHeader;
  readonly byteLength: number;
  readonly count: number;
  /** x, y, w, h per tile, in CSS pixels of `header.width` x `header.height`. */
  readonly rects: Float32Array;
  readonly parent: Uint32Array;
  readonly node: Uint32Array;
  readonly items: Uint32Array;
  readonly meta: Uint32Array;
  readonly size: Float64Array;
  readonly nameEnd: Uint32Array;
  readonly names: Uint8Array;
  /** Per tile, an index into `header.types` (`NO_TYPE`: unknown). */
  readonly types: Uint8Array;
  /** Tiles in the view folder itself are 0..topCount; a folder tile's are childStart..+childCount. */
  readonly topCount: number;
  readonly childStart: Uint32Array;
  readonly childCount: Uint32Array;

  private constructor(buf: ArrayBuffer) {
    const u32 = new Uint32Array(buf, 0, 2);
    if (u32[0] !== MAGIC) throw new Error('not a QuickSpace frame');
    const headerLen = u32[1];
    this.byteLength = buf.byteLength;
    this.header = JSON.parse(utf8.decode(new Uint8Array(buf, 8, headerLen)));
    const n = (this.count = this.header.tiles);

    let off = align8(8 + headerLen);
    const take = <T>(make: (b: ArrayBuffer, o: number, l: number) => T, bytesEach: number, len: number): T => {
      const view = make(buf, off, len);
      off = align8(off + len * bytesEach);
      return view;
    };
    this.rects = take((b, o, l) => new Float32Array(b, o, l), 4, 4 * n);
    this.parent = take((b, o, l) => new Uint32Array(b, o, l), 4, n);
    this.node = take((b, o, l) => new Uint32Array(b, o, l), 4, n);
    this.items = take((b, o, l) => new Uint32Array(b, o, l), 4, n);
    this.meta = take((b, o, l) => new Uint32Array(b, o, l), 4, n);
    // size and name_end share one run of 12 bytes per tile before padding.
    this.size = new Float64Array(buf, off, n);
    this.nameEnd = new Uint32Array(buf, off + 8 * n, n);
    off = align8(off + 12 * n);
    this.names = new Uint8Array(buf, off, this.header.names);
    off = align8(off + this.header.names);
    this.types = new Uint8Array(buf, off, n);

    // Siblings are adjacent and parents come first, so one pass finds every range.
    this.childStart = new Uint32Array(n);
    this.childCount = new Uint32Array(n);
    let top = 0;
    for (let i = 0; i < n; i++) {
      const p = this.parent[i];
      if (p === NO_PARENT) top++;
      else if (this.childCount[p]++ === 0) this.childStart[p] = i;
    }
    this.topCount = top;
  }

  /** Decodes a command or channel reply; null for an empty one. */
  static decode(data: unknown): Frame | null {
    let buf: ArrayBuffer | null = null;
    if (data instanceof ArrayBuffer) buf = data;
    else if (data instanceof Uint8Array) buf = data.slice().buffer;
    else if (Array.isArray(data)) buf = new Uint8Array(data).buffer;
    return buf && buf.byteLength > 0 ? new Frame(buf) : null;
  }

  kind(i: number): number {
    return this.meta[i] & 0xff;
  }
  depth(i: number): number {
    return (this.meta[i] >>> 8) & 0xff;
  }
  flags(i: number): number {
    return (this.meta[i] >>> 16) & 0xff;
  }
  hasHeader(i: number): boolean {
    return ((this.meta[i] >>> 24) & 1) === 1;
  }

  /** The type id of tile `i` (`header.types`), or null when it wasn't worked out. */
  typeId(i: number): string | null {
    return this.header.types[this.types[i]] ?? null;
  }

  /** Extension of a file tile in lower case, without the dot; '' if it has none. Reads the bytes directly: this runs over every tile. */
  extension(i: number): string {
    const start = i === 0 ? 0 : this.nameEnd[i - 1];
    const end = this.nameEnd[i];
    let dot = -1;
    for (let k = end - 1; k > start; k--) {
      if (this.names[k] === 0x2e) {
        dot = k;
        break;
      }
    }
    if (dot < 0 || end - dot > 13) return '';
    let ext = '';
    for (let k = dot + 1; k < end; k++) {
      const b = this.names[k];
      if (b > 0x7f) return ''; // not an extension the table could know
      ext += String.fromCharCode(b >= 0x41 && b <= 0x5a ? b + 32 : b);
    }
    return ext;
  }

  name(i: number): string {
    const start = i === 0 ? 0 : this.nameEnd[i - 1];
    return utf8.decode(this.names.subarray(start, this.nameEnd[i]));
  }

  /** Full path of a tile; for a Rest tile, of the folder holding its items. */
  path(i: number): string {
    const parts: string[] = [];
    for (let t = this.kind(i) === Kind.Rest ? this.parent[i] : i; t !== NO_PARENT; t = this.parent[t]) {
      parts.push(this.name(t));
    }
    const sep = this.header.sep;
    let path = this.header.path;
    for (let k = parts.length - 1; k >= 0; k--) {
      path += (path.endsWith(sep) ? '' : sep) + parts[k];
    }
    return path;
  }

  /** The deepest tile containing the point, or -1. Descends one folder at a time. */
  hit(x: number, y: number): number {
    const r = this.rects;
    let found = -1;
    let start = 0;
    let end = this.topCount;
    for (let i = start; i < end; i++) {
      const o = 4 * i;
      if (x >= r[o] && y >= r[o + 1] && x < r[o] + r[o + 2] && y < r[o + 1] + r[o + 3]) {
        found = i;
        start = this.childStart[i];
        end = start + this.childCount[i];
        i = start - 1;
      }
    }
    return found;
  }

  /** The folder a click on tile `i` opens: the tile itself or its nearest enclosing folder tile. */
  folderAt(i: number): number {
    let t = i;
    while (t !== -1 && t !== NO_PARENT && this.kind(t) !== Kind.Dir) t = this.parent[t];
    return t === NO_PARENT ? -1 : t;
  }
}

export function scan(path: string, view: View, onFrame: (frame: Frame) => void): Promise<ScanSummary> {
  const channel = new Channel<ArrayBuffer>();
  channel.onmessage = (message) => {
    const frame = Frame.decode(message);
    if (frame) onFrame(frame);
  };
  return invoke<ScanSummary>('scan', { path, view, onFrame: channel });
}

/** A frame from the finished tree, or null while a scan runs (it arrives on the scan channel). */
export async function layout(view: View): Promise<Frame | null> {
  return Frame.decode(await invoke('layout', { view }));
}

/**
 * A frame of `view.folder` laid out at the zoom where the tile of `node` fills
 * a window of `view.width` by `view.height`, less `margin` on every side. The
 * search starts at `zoom` and stops at `maxZoom`; the frame's `header.focus`
 * says where it ended up. Null while a scan runs, or if the folder has no tile.
 */
export async function focus(
  view: View,
  node: number,
  zoom: number,
  maxZoom: number,
  margin: number,
): Promise<Frame | null> {
  return Frame.decode(await invoke('focus', { view, node, zoom, maxZoom, margin }));
}

/**
 * Saves `png` to a file the user picks, and gives back the path written, or
 * null if they dismissed the dialog. The bytes go as a raw body, so a
 * multi-megabyte image doesn't cross the IPC as a JSON number array.
 */
export async function exportPng(png: Blob): Promise<string | null> {
  return invoke<string | null>('export_png', new Uint8Array(await png.arrayBuffer()));
}

/**
 * Shows the item in the desktop's file manager. Takes the node, not a path:
 * the frame's names are decoded for display, so a name that isn't valid
 * Unicode would not survive the trip back.
 */
export const reveal = (node: number) => invoke<void>('reveal', { node });

/** What this desktop calls its file manager, for the menu item. */
export const fileManager = () => invoke<string>('file_manager');

/** One item as the treemap knows it, for the menu and the delete dialog. */
export interface Item {
  node: number;
  name: string;
  path: string;
  /** A [`Kind`] value. */
  kind: number;
  /** Size on disk. */
  size: number;
  /** For folders, the items below it at all depths. */
  items: number;
}

export interface Deleted {
  path: string;
  /** Size on disk of what went, as the scan had it. */
  size: number;
  /** The deleted item's folder, to show if the view was inside it. */
  parent: number;
}

/**
 * Moves the item to the recycle bin and drops it from the scanned tree, so
 * the treemap updates without rescanning. Never deletes permanently.
 *
 * Takes the node rather than a path for the same reason as `reveal`, and here
 * it matters far more: the path the dialog showed is a display rendering, and
 * the delete must land on the file the user was actually looking at.
 */
export const deleteToTrash = (node: number) => invoke<Deleted>('delete_to_trash', { node });

// The cleanup advisor. The API key stays in Rust: the webview can save one and
// see the last four characters of what is saved, never read it back.

/** Who gives the advice: a model on OpenRouter, or Claude Code on this computer. */
export type Source = 'open_router' | 'claude';

/** Claude Code on this computer (`claude::Status`). */
export interface ClaudeStatus {
  path: string | null;
  version: string | null;
  /** Found, is Claude Code, and new enough. */
  usable: boolean;
  /** Null when it could not be asked. */
  signed_in: boolean | null;
  /** "claude.ai" for a subscription, "api_key" and others. */
  auth_method: string | null;
  plan: string | null;
  /** Names of API settings in the environment, which could cost money. */
  env_names: string[];
  problem: string | null;
}
export const NO_CLAUDE: ClaudeStatus = {
  path: null,
  version: null,
  usable: false,
  signed_in: null,
  auth_method: null,
  plan: null,
  env_names: [],
  problem: null,
};

/** Claude Code can answer: it is there, signed in, and it is settled whether it may use API settings it finds. */
export const claudeReady = (settings: AdvisorSettings | null, claude: ClaudeStatus | null): boolean =>
  !!claude?.usable && claude.signed_in !== false && (claude.env_names.length === 0 || settings?.claude_env != null);

/** Who answers: the user's choice, otherwise OpenRouter if there is a key, otherwise Claude Code if it is there. */
export const sourceOf = (settings: AdvisorSettings | null, claude: ClaudeStatus | null): Source =>
  settings?.source ?? (!settings?.has_key && claude?.usable ? 'claude' : 'open_router');

export const CLAUDE_MODELS: Record<string, string> = { sonnet: 'Sonnet', opus: 'Opus' };

/** Light or dark, or whatever the system is. */
export type Look = 'system' | 'light' | 'dark';

/** The app's settings, of which the advice has the most. */
export interface AdvisorSettings {
  look: Look;
  /** How the treemap starts: its colours, and how many folders deep it draws. */
  colours: ColorMode;
  detail: number;
  /** Scan `last_scan` again at the start; it is only kept while this is on. */
  rescan: boolean;
  last_scan: string | null;
  has_key: boolean;
  /** "…" and the last four characters of the saved key. */
  key_hint: string | null;
  /** Where the key is kept, in words, for the settings text. */
  storage: string;
  /** The model in use: the chosen one, or the default. */
  model: string;
  default_model: string;
  /** The user has seen what an analysis sends to OpenRouter and agreed. */
  consented: boolean;
  /** The user's choice; null until they make one (see `sourceOf`). */
  source: Source | null;
  claude_consented: boolean;
  claude_model: string;
  claude_models: string[];
  /** Whether Claude Code may use API settings in the environment; null until asked. */
  claude_env: boolean | null;
  /** Look for a newer version by itself. */
  check_updates: boolean;
  version: string;
  /** Empty on a first start. */
  last_seen_version: string;
}

export interface KeyCheck {
  /** OpenRouter answered and accepted the key. */
  verified: boolean;
  label: string | null;
  /** US dollars spent with this key, and its limit, if it has one. */
  usage: number | null;
  limit: number | null;
  is_free_tier: boolean | null;
  /** Why it couldn't be checked, when it couldn't. */
  note: string | null;
}

export interface ModelInfo {
  id: string;
  name: string;
  context: number;
  /** US dollars per million tokens. */
  prompt_per_m: number;
  completion_per_m: number;
}

export interface Preview {
  /** Exactly the text an analysis sends. */
  payload: string;
  candidates: number;
  approx_tokens: number;
  model: string;
}

export type Risk = 'safe' | 'low' | 'medium' | 'high';
/** How sure the model says it is about what the item is and what removing it does. */
export type Confidence = 'high' | 'medium' | 'low';
export type AdviceAction = 'delete' | 'review' | 'move_or_archive' | 'use_system_tool';
export type AdviceCategory =
  | 'cache'
  | 'temp'
  | 'build_or_dependencies'
  | 'logs_and_dumps'
  | 'installers_and_images'
  | 'old_downloads'
  | 'virtual_disk'
  | 'media'
  | 'system'
  | 'other';

/** One recommendation: an `Item` (same fields, so it can go to the delete dialog) plus the advice. */
export interface Recommendation extends Item {
  /** The folder holding it, for "show in treemap". */
  parent: number;
  age_days: number | null;
  title: string;
  reason: string;
  /** What happens to the user if it is removed. */
  impact: string;
  how_to: string | null;
  category: AdviceCategory;
  action: AdviceAction;
  risk: Risk;
  confidence: Confidence;
  /** The advisor never offers to delete it from the panel. */
  protected: boolean;
}

export interface Analysis {
  summary: string;
  recommendations: Recommendation[];
  tips: string[];
  /** Size of the recommended safe or low-risk deletions, nested ones counted once. */
  reclaimable_bytes: number;
  model: string;
  source: Source;
  usage: { prompt_tokens: number; completion_tokens: number; cost: number | null } | null;
  /** How many items the model was shown. */
  candidates: number;
  /** The answer was cut off; these are the recommendations it had finished. */
  partial: boolean;
}

export const advisorSettings = () => invoke<AdvisorSettings>('advisor_settings');
export const advisorClaudeStatus = () => invoke<ClaudeStatus>('advisor_claude_status');
export const advisorSave = (
  update: Partial<
    Pick<
      AdvisorSettings,
      | 'look'
      | 'colours'
      | 'detail'
      | 'rescan'
      | 'last_scan'
      | 'check_updates'
      | 'model'
      | 'consented'
      | 'source'
      | 'claude_consented'
      | 'claude_model'
      | 'claude_env'
      | 'last_seen_version'
    >
  >,
) =>
  invoke<void>('advisor_save', { update });
/** Checks the key with OpenRouter and saves it. Rejects if OpenRouter refuses the key. */
export const advisorSetKey = (key: string) => invoke<KeyCheck>('advisor_set_key', { key });
export const advisorCheckKey = () => invoke<KeyCheck>('advisor_check_key');
export const advisorClearKey = () => invoke<void>('advisor_clear_key');
export const advisorModels = (refresh = false) => invoke<ModelInfo[]>('advisor_models', { refresh });
/** What an analysis would send, without sending it. */
export const advisorPreview = (source: Source) => invoke<Preview>('advisor_preview', { source });
/** Rejects with "cancelled" if cancelled or if a new scan replaced the tree meanwhile. */
export const advisorAnalyze = (source: Source) => invoke<Analysis>('advisor_analyze', { source });
export const advisorCancel = () => invoke<void>('advisor_cancel');

export interface UpdateInfo {
  latest: string;
  newer: boolean;
  /** Whether this system can install it from here; otherwise only the download page. */
  installs: boolean;
  /** Every version the update brings, newest first, with its release notes. */
  missed: { version: string; notes: string }[];
}
/** Asks GitHub for the newest release. Rejects with a sentence when it can't tell. */
export const checkUpdate = () => invoke<UpdateInfo>('check_update');
/**
 * Downloads the newest version, checks its signature, installs it and restarts.
 * `onprogress` gets the percent downloaded, -1 while the size is unknown. Only
 * returns when it failed.
 */
export async function installUpdate(onprogress: (percent: number) => void): Promise<void> {
  const off = await listen<number>('update-progress', (e) => onprogress(e.payload));
  try {
    await invoke<void>('install_update');
  } finally {
    off();
  }
}
/** The install button's words: null before it is pressed, then the progress. */
export function installLabel(version: string, progress: number | null): string {
  if (progress === null) return `Install ${version}`;
  if (progress < 0) return 'Downloading…';
  if (progress >= 100) return 'Installing…';
  return `Downloading ${progress}%`;
}
export const openDownloadPage = () => invoke<void>('open_download_page');

export const cancelScan = () => invoke<void>('cancel_scan');
export const pickFolder = () => invoke<string | null>('pick_folder');
/** The path meant by what was typed: "c/", "~", "%appdata%", "downloads"… */
export const resolvePath = (typed: string) => invoke<string>('resolve_path', { typed });
export const startupPath = () => invoke<string | null>('startup_path');
export const places = () => invoke<string[]>('places');
