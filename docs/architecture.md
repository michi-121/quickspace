# QuickSpace: scanning research, architecture and stack proposal

Status: proposal, pending confirmation on the open questions in §5.
Implemented so far: the shared tree, the walker, the treemap layout and view,
the desktop app, and the MFT scanner (`qs-ntfs`, in process; no helper yet).

QuickSpace is a cross-platform (Windows/macOS/Linux) desktop disk space
analyzer combining WizTree's scan speed with SpaceSniffer's responsive
click-to-drill-down treemap.

## 1. Research summary

### 1.1 How MFT scanning works on Windows

**Why it's fast:** NTFS stores one fixed-size record (usually 1 KiB) per file
and folder in a single table, the Master File Table (`$MFT`). Each record
holds the name, the parent folder's record number and the sizes. Reading
that table in large, mostly sequential chunks replaces millions of
per-directory system calls. Because parents are record numbers, building
the tree is just array indexing, with no path strings or lookups.

**Steps and APIs:**
1. **Open the volume:** `CreateFileW("\\.\C:", GENERIC_READ,
   FILE_SHARE_READ|FILE_SHARE_WRITE, OPEN_EXISTING)`.
   - This needs an **elevated administrator token**, because the volume
     device only grants access to Administrators and SYSTEM.
   - Check elevation with `GetTokenInformation(TokenElevation)`.
2. **Get the geometry:** `DeviceIoControl(FSCTL_GET_NTFS_VOLUME_DATA)`
   returns cluster size, record size, `MftStartLcn` and
   `MftValidDataLength`.
3. **Find the whole MFT:** the MFT can be fragmented.
   - Record 0 is the MFT's own record. Decoding its `$DATA` run list gives
     every extent.
   - Its `$BITMAP` marks which records are in use, so unused ranges can be
     skipped.
4. **Bulk read:** read each extent with `ReadFile` in multi-MB chunks.
   Reads must be sector-aligned.
5. **Parse records in parallel:** records are fixed-size and independent,
   so chunks can be parsed on all cores. For each record:
   - Check the `FILE` signature and apply the **update-sequence fixups**.
     A mismatch means a torn or corrupt record: skip it.
   - `$FILE_NAME` (0x30): parent reference (48-bit record number + 16-bit
     sequence number) and the name. Skip DOS-only 8.3 names. Several real
     names on one record means hard links.
   - `$DATA` (0x80): for resident data, the size is the value length. For
     non-resident data, the header has the real size, the allocated size
     and the compressed size. Named `$DATA` streams (alternate data
     streams) also use disk space.
   - `$ATTRIBUTE_LIST` (0x20): some attributes may live in extension
     records, which must be merged into the base record.
   - Ignore the sizes stored in `$FILE_NAME`; NTFS doesn't keep them
     current.
6. **Link and sum:**
   - Put records in a dense array indexed by record number. The root
     folder is record 5.
   - Check sequence numbers: a mismatch means the parent was deleted and
     its record reused, so the entry is an orphan.
   - One bottom-up pass adds up the sizes.

**Related APIs:**
- **`FSCTL_ENUM_USN_DATA`** (the call Everything-style search tools use)
  returns names and parents but **no sizes**, so it can't replace raw
  parsing here.
- **`FSCTL_READ_USN_JOURNAL`** reads the change journal. Save the next USN
  before scanning and replay the journal afterward; this fixes changes
  made during the scan and gives cheap live updates later.
- **`FSCTL_GET_NTFS_FILE_RECORD`** fetches one record at a time, which is
  too slow for bulk reads.

**Limits and pitfalls:**
- Works on NTFS only (not ReFS, FAT or exFAT, and not network drives), and
  requires admin.
- The volume is live, so a few records may be mid-write. The parser has
  to tolerate them.
- BitLocker is fine once the volume is unlocked.
- WOF/CompactOS-compressed files keep their real bytes in a
  `WofCompressedData` stream. Sum the allocated size across all streams.
- Hard links should be counted once.

### 1.2 How dua-cli and gdu get their speed without OS tricks

**gdu (Go):**
- Starts one goroutine per directory, all sharing one limit:
  `make(chan struct{}, 2*runtime.GOMAXPROCS(0))`. That is 2x the logical
  CPU count.
- Lists each directory with `os.ReadDir`, then calls `Info()` (an lstat)
  per entry.
- Has a `--sequential` mode for spinning disks, where parallel seeks slow
  things down.
- README benchmark on a home directory: gdu took 4.7s cold vs `du` at
  30.6s. With a warm cache, gdu took 0.47s.

**dua-cli (Rust):** it no longer uses `jwalk`, which many write-ups still
say it does. It now has its own traversal crate, `dua-core`:
- **Scheduling:** a work-stealing pool built on `crossbeam-deque`. There
  is a global queue plus one queue per thread. Idle threads sleep, and
  each successful steal wakes one more, so threads only ramp up while
  there's work.
- **Linux:** reading a directory and stat-ing its entries are separate
  small jobs, so the stats for one huge directory spread across threads.
- **Windows:** `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`
  returns size, allocated size, attributes and file ID for a whole buffer
  of entries in one call. No per-file stat.
- **macOS:** `getattrlistbulk` returns names, sizes and types in bulk. It
  can also read APFS clone IDs so cloned files count once
  (`--deduplicate-apfs-clones`).
- **Memory:** about 60MB per 1M entries, with u32 indices (so at most
  2^32-1 entries).

**Techniques the fallback walker will copy:**

| Technique | Why |
|---|---|
| One directory = one job, on a work-stealing queue | Balances deep and wide trees automatically |
| More threads than cores (gdu uses 2x) | Workers mostly wait in syscalls, and SSDs handle many parallel requests. *Not borne out on Windows/NTFS with a warm cache; see benchmarks.md* |
| Get metadata in bulk with the listing (Windows, macOS) | Removes one syscall per file |
| Linux: `statx` relative to the directory's fd, run as parallel stat jobs | Avoids re-resolving full paths; stat is the bottleneck |
| Store parent index + name, never full paths | Less memory, fewer allocations |
| Don't follow links or cross filesystems; dedupe hard links only when link count > 1 | Correct results, no loops |
| Sequential mode on HDDs | Parallel random seeks are slower than one sequential walk |

**No MFT equivalent on macOS or Linux:** ext4, btrfs and APFS metadata can
be read raw with root. But it's spread across B-trees, the format differs
per filesystem, and the OS cache already makes repeat walks fast. Not
worth building at first. The `Scanner` interface leaves room to add one
later.

## 2. Scanning architecture

```
[WebView]  Svelte UI - WebGL2 treemap - virtualized tree table
     ^ small binary layout buffers                 |
     |                                             v commands
[Rust core, unelevated]
   Session - TreeStore (qs-model) - Layout (qs-treemap)
                 ^ entry batches <- TreeBuilder (single writer)
   ScanOrchestrator (qs-scan): picks strategy, falls back on error
      |- WalkScanner   every OS and filesystem, in process
      `- MftScanner    Windows + NTFS only
            |- in process, if the app is already elevated
            `- else -- named pipe (user-only ACL) --> qs-mft-helper.exe (UAC prompt)
                                                      volume handle - MFT parse - USN journal
```

### Choosing a strategy
1. **Identify the volume:** resolve the target to its volume and read the
   filesystem type and drive type (Windows: `GetVolumePathNameW`,
   `GetVolumeInformationW`, `GetDriveTypeW`; Unix: `statfs` and the mount
   table).
2. **Windows, NTFS, local disk:**
   - If the app is elevated, use MFT in process (built).
   - If not, today it simply walks and the footer says "not admin"; the
     offer to relaunch elevated comes with the helper below.
   - For a subfolder, use the walker, unless an MFT snapshot of that
     volume is already in memory; then re-root it instantly.
3. **Automatic fallback (built):** any MFT failure switches to the walker,
   and the UI shows a badge with the reason. Failures include access denied,
   a missing NTFS signature, too many bad records, or a cancelled UAC
   prompt. `qs_scan::select` runs the checks in the order that gives the
   most useful reason (volume root, local disk, NTFS, elevated), and every
   progress report carries the `Engine` that produced it, so the badge is
   right mid-scan too. `qs-scan`'s `mft` feature (on by default) compiles
   the whole path in or out.
4. **Everything else uses the walker:** macOS, Linux, ReFS/exFAT/FAT/
   network drives on Windows, and non-admin scans.
5. **Spinning disks:** if one is detected (Linux `queue/rotational`,
   Windows `StorageDeviceSeekPenaltyProperty`), the walker drops to 1-2
   threads.

### MFT scanner
Implemented in `qs-ntfs`, in process; the helper below is still to do, so an
MFT scan needs the whole app to run elevated.
- **Pipeline (built):** one reader thread does sequential extent reads in
  4 MiB chunks -> parser threads (plain `std::thread`, not `rayon`: the
  reader is the bottleneck, so at most 8 help) apply fixups and keep names,
  sizes and flags -> the calling thread merges chunks into a dense array
  indexed by record number, reporting progress 10x/s -> extension records
  are merged into their base records -> names are grouped by parent with a
  counting sort -> one breadth-first pass from record 5 builds the shared
  tree, so each folder's children land in one contiguous range, as the
  model requires. Buffers are recycled and bounded, so memory doesn't
  depend on MFT size.
- **Sizes:** the unnamed `$DATA` stream gives the logical size; the
  clusters of every `$DATA` stream (named ones included, so WOF/CompactOS
  and alternate data streams count) give the size on disk, taking the
  compressed/sparse field where present. Resident data uses no clusters.
  `$BadClus`'s volume-spanning `$Bad` stream is ignored. Hard links count
  once; a name whose parent is gone or reused is dropped as an orphan.
- **Portable parser (built):** it reads from any byte source. Only opening
  the volume and the FSCTL call are Windows-only, so the parser is tested
  on an `mkntfs` image on any OS, cross-checked against 7-Zip's reading of
  the same image, plus hand-built records for hard links, extension
  records, junctions, orphans and torn records, and a corruption loop.
  A `cargo-fuzz` target is still to add: this code runs elevated on raw
  disk bytes.
- **Still to do:** skipping unused record ranges via `$MFT:$BITMAP`, and
  replaying the USN journal for changes made during the scan.

### Elevated helper (Windows)
- A tiny separate exe with no webview, bundled as a Tauri sidecar and
  started via `ShellExecuteExW` with the `runas` verb.
- It streams compact binary records over a named pipe that only the
  launching user can open.
- Its commands are read-only (scan, follow journal).
- **Why not run the whole app elevated (WizTree's approach):** the
  webview would run as admin, which is a bigger attack surface. Windows
  also blocks drag-and-drop from Explorer into elevated windows.
- If the user starts the app as admin anyway, it skips the helper.
- An elevated scan shows names of files the user normally can't open, as
  WizTree does. This will be documented.

### Parallel walker
Implemented in `qs-scan/src/walker` (benchmarks: [benchmarks.md](benchmarks.md)).
- **Pool:** dua-core-style work stealing on `crossbeam-deque`: LIFO
  per-thread deques, idle threads steal half of another queue, sleep on a
  condvar. Linux stat-batch jobs are still to do.
- **Per-OS directory reader:**
  - Windows (done): `NtOpenFile` relative to the parent's handle, then
    `NtQueryDirectoryFile(FileIdFullDirectoryInformation)` in 64 KiB
    buffers. No per-file syscalls, and path length doesn't matter. Every
    open passes `FILE_OPEN_REPARSE_POINT`: junctions are never followed and
    cloud-file providers are never asked to hydrate. On NTFS, hard links
    are counted once by file ID (the builder keeps a set of IDs).
  - macOS: `getattrlistbulk`, plus clone IDs. Linux: `getdents64` +
    `statx` via `rustix`. Both still to do; today both use a `std::fs`
    baseline (one `fstatat` per entry, links counted once when nlink > 1).
- **Single writer:** after listing a folder, a worker reserves a contiguous
  block of node ids from an atomic counter, sends the batch to the builder,
  and only then queues the subfolders. So the builder always sees a folder
  before its contents and can push totals up the ancestor chain per batch;
  workers never take locks.
- **Threads:** measured on Windows/NTFS, throughput peaks around half the
  logical CPU count and more threads only add kernel lock contention.
  Default is one per logical CPU until cold-cache scaling is measured.

### Shared tree model (`qs-model`)
- A flat array of 40-byte nodes: parent, first child and child count as
  u32 indices, name offset and length into a string pool, kind, flags,
  logical size, allocated size and item count (totals for folders).
- Children occupy one contiguous index range, assigned when the folder is
  listed, and always come after their parent. No sibling pointers are
  needed, and a reverse pass visits children before parents. A size-sorted
  child order for layout is still to do.
- On Windows, names are stored as WTF-8 so invalid UTF-16 names survive.
- Synthetic nodes: **Free space**, **Unknown** (used space minus scanned:
  snapshots, access-denied folders), and **NTFS metadata**.
- Target: about 60MB per 1M entries, the same as dua.

### Treemap and live updates
- **Layout in Rust:** a squarified layout for the current view only. The
  work and the data sent to the UI depend on screen size, not file count.
  `qs-treemap` has the layout; `qs-view` nests it over the tree, breadth
  first:
  - children that would get under 16 px² are merged into one "N small
    items" tile before sorting;
  - folders get a 16 px name strip when there's room;
  - at most 250K tiles per layout.
- **Transfer:** one binary frame per layout (format on `qs_view::encode`),
  read in JavaScript through typed-array views without per-tile parsing.
  Commands return it via `tauri::ipc::Response`, and scans stream it over
  a `tauri::ipc::Channel`.
- **File types:** "By file type" colours come from one table,
  `qs_model::filetype`, shared with the advisor. A file is classified by
  extension; one with none, or an unknown one, takes its type from the folder
  it sits in when that says what it is (`Cache_Data`, `.git`, `blobs`, an
  `.indexeddb.blob` folder), because on a real profile almost a fifth of all
  bytes were extensionless cache entries. Each frame carries a type per tile
  (the last column, indexing the header's `types`). A folder tile drawn closed,
  or a merged "N small items" tile, has no file of its own to classify, so it
  is coloured by what most of its bytes are (a majority, else "Mixed"), from a
  `TypeIndex`: one pass over the finished tree, one byte per node, built the
  first time a layout asks for types and dropped on a delete or a rescan.
  While a scan runs it doesn't exist, and folders read "not sorted yet". The
  legend adds up the solid tiles by the type they are coloured as, and names
  what "Other" is made of (its biggest unrecognised extensions).
- **Drawing:** WebGL2 draws all rectangles in one instanced call, with
  cushion shading. Labels (a 2D canvas) and hover hit-testing (descending
  the frame's folder tiles) run in the frontend, so hovering never crosses
  IPC.
- **Drill-down:** a click is a layout of the clicked folder's in-memory
  subtree. On the C: drive in benchmarks.md (3.97M nodes), frames take
  0.5-5 ms in Rust and are 0.2-2.5 MB. Click to screen measured 6-17 ms
  (median 8 ms) in the release app. The GPU zoom transition is optional
  polish, not needed to feel instant.
- **Zooming onto a folder:** a click on a folder that fills less than about
  80% of the window zooms onto it instead (up to 8x, the layout is made that
  much larger so small files get tiles of their own); a click on one that
  already fills it opens it as a new page. A layout at another size isn't
  the same picture scaled (padding and name strips are fixed pixels, and
  which files are too small to draw depends on the size), so the `focus`
  command lays the view out at a guessed zoom, measures the folder's real
  tile, corrects the zoom and repeats (`qs_view::fit`, at most four passes),
  and the camera then eases to the measured tile; nothing is aimed from the
  previous layout. Folders zoomed into are sent as `open`: they are drawn
  open past the level-of-detail limit and the levels inside them are counted
  from them, so zooming into a folder shows its subfolders rather than a
  larger solid block. Going back to 1x, or opening a page, forgets them.
- **During a walk:** every progress report (10x/s) lays out the current
  view of the partial tree and streams it, so the treemap grows live like
  SpaceSniffer. Clicks during a walk retarget the next report (up to
  ~100 ms). The finished tree then serves clicks directly. MFT scans finish
  in seconds, so they may only need a progress bar.
  - The builder marks folders whose subtree isn't finished
    (`FLAG_SCANNING`, cleared bottom-up as the last subfolder's listing
    arrives). Frames carry it, and the UI draws those folders with drifting
    stripes and labels totals "so far".
  - Sizes, and so tile order, change every frame, so branch hues are kept
    per node rather than by rank. A branch that grows into the largest few
    with a hue close to a bigger branch's is recoloured once.
- **Phase 2:** live updates through the USN journal on NTFS, and the
  `notify` crate elsewhere.

### Cleanup advisor (OpenRouter)
`qs-advisor` (no UI, no Tauri) plus `apps/desktop/src-tauri/src/advisor.rs`.
The user brings their own OpenRouter key; a model reads a digest of the scan
and says what could go.

- **Digest, not tree:** the tree is far too big to send and has no
  timestamps. The digest is a couple of hundred numbered candidates, about
  20K tokens for a 1.5M-file scan, built in about 0.2 s. Items get on it four
  ways: best-first expansion of the largest folders (a folder that is 90% one
  item is expanded but not listed, so one deep chain can't fill the list), the
  largest files, name patterns (`rules.rs`: caches, temp, dependency and build
  folders, dumps, disk images, Windows upgrade leftovers, game and model
  libraries), and sets of big files with the same name and size (possible
  copies; never under a protected path).
- **What a folder says about itself:** a path and a size rarely say what a
  folder is, so each listed folder also carries the kinds of file that hold
  most of its bytes (`contents`, from the same `filetype::fold` pass the
  treemap uses), its biggest direct entries with their ages (`largest_inside`)
  and the days since an entry was last added or removed (`changed_days`). The
  whole scan's bytes per kind (`by_kind`) opens the document. File and folder
  ages come from a `stat` of the candidates and their biggest entries at
  analysis time (a few hundred), so the scanners and the 40-byte node are
  untouched.
- **Answers by id:** the model returns candidate ids, never paths, in a
  strict JSON schema. `response.rs` drops unknown and repeated ids, unknown
  words read as the cautious value, and a protected path (`rules::is_protected`:
  the OS, program and system folders) is never left as "delete" or "safe".
  Each recommendation also carries `impact` (what the user loses) and
  `confidence`; the schema puts `reason` before the verdict fields, since a
  model writes in property order. Local checks then overrule the model: low
  confidence can't be a delete, only high confidence can say "safe", and if
  every copy of a duplicate set would be deleted the last one is kept.
  Everything a model writes is capped in length. Names on disk are untrusted
  input to the prompt, so the model's output can't do anything by itself: the
  panel's delete goes through `delete_to_trash` by node id, after the usual
  confirmation, and only for `delete` advice on unprotected items.
- **Privacy:** only names, sizes and ages leave the machine, never contents
  (that includes the names of a folder's biggest entries).
  `Redactor` replaces the account name (as a whole path segment) and email
  addresses (mail clients put them in file names) before sending. The first
  analysis shows the exact payload and asks; "Preview what's sent" shows it
  any time, and the consent dialog and the request use the same `payload()`.
  Requests set `provider.data_collection: "deny"` and
  `require_parameters: true`, so OpenRouter only routes to providers that
  don't keep or train on prompts and that honour the schema. There is no
  setting to lift either: a model only offered by providers that keep
  prompts can't be used, and the run fails with a message saying so.
- **Cost:** OpenRouter returns what each run cost (`usage.cost`, in US
  dollars) with the answer, and the panel shows it with the token counts
  under the summary. If a reply carries no cost, the panel says so instead
  of guessing.
- **Key handling:** the key lives in the OS credential store (Windows
  Credential Manager, macOS Keychain, Secret Service on Linux) through
  `keyring`, is checked against OpenRouter before it is saved, and never goes
  back to the webview (which gets only its last four characters). The
  webview's CSP forbids network access, so every call is made from Rust.
  The client only speaks HTTPS, follows no redirects, and no error text
  contains the key.
- **Default model:** `~google/gemini-flash-latest`, OpenRouter's alias for the
  newest Gemini Flash, so the default follows Google's current Flash instead
  of a release that ages. The trade-off is that answers and price can change
  when the alias moves. At the time of writing it offers structured outputs,
  a 1M-token window and $0.75/$3.75 per million tokens, a few cents per run
  at most. The picker lists every model with structured-output support.
  `tests/live.rs` (network, no key) fails when the alias stops being offered.
- **Not verified:** a real chat completion, which needs a paid key. The
  request and reply handling are tested against a local mock server; the
  model list, TLS and error mapping are checked against the real API.

## 3. Tech stack

**Recommendation: Rust + Tauri 2, under these conditions.**

**Why Rust for the engine:**
- No garbage-collector pauses with 10M-node trees.
- Direct access to every API above.
- dua-core already proves this walker design in Rust.

**Why Tauri 2 for the shell:**
- The treemap is one GPU canvas, but everything around it is much faster
  to build well in web UI: tree table, file-type breakdown, context
  menus, admin and Full Disk Access onboarding.
- You get installers, signing, an updater and sidecar bundling (for the
  helper) out of the box.
- It is far lighter than Electron.

**Conditions:**
1. Never send tree-sized data over IPC. Layout stays in Rust and only
   screen-sized binary buffers go across.
2. Use WebGL2, not WebGPU, because the Linux webview doesn't support
   WebGPU.
3. Keep the engine crates independent of the UI.
4. Linux is the weak spot. WebKitGTK performance and stability are
   long-standing complaints in Tauri's tracker, and Tauri has no ETA for
   a Chromium alternative on Linux.

**When to choose differently:** if Linux is a primary target, or an early
test shows the treemap can't stay smooth on WebKitGTK, use **egui +
wgpu**: pure Rust, one renderer on every OS, no IPC. Because of condition
3, that swap only replaces `apps/desktop`. Skip Electron (heavy, no
benefit), Go/Wails (garbage collection with huge trees, and the same
webview problem) and Qt (slower to build safely, licensing).

| Area | Choice |
|---|---|
| Engine | Rust 2024 edition, Cargo workspace (`mimalloc` measured and dropped: same speed, 2x peak memory) |
| OS bindings | `windows-sys`; `rustix` (Linux); `libc` (macOS `getattrlistbulk`) |
| Parallelism | `crossbeam-deque` / `crossbeam-channel` (walker), `rayon` (MFT parse) |
| Shell | Tauri 2 + dialog, opener, updater and log plugins; helper bundled via `externalBin` |
| Frontend | TypeScript, Vite, Svelte 5, hand-written WebGL2 (no graphics library) |
| Misc | `trash` (move to Recycle Bin/Trash), `notify` (phase 2) |
| Advisor | `ureq` (blocking HTTPS, rustls) for OpenRouter, `keyring` for the API key |
| Testing | `cargo-nextest`, `proptest` (layout rules), `cargo-fuzz` (NTFS parser), `ntfs` crate to cross-check the parser, `divan` for micro-benchmarks, `hyperfine` against dua/gdu/WizTree |

The MFT parser should be hand-written rather than built on the `ntfs`
crate. That crate is designed for reading a filesystem file by file, not
for bulk-parsing millions of records with minimal allocation. It stays
useful as a reference in tests.

## 4. Folder structure

```
quickspace/
|-- Cargo.toml                  # workspace root: members, shared deps, release profile
|-- rust-toolchain.toml
|-- docs/
|   |-- architecture.md
|   `-- adr/                    # short decision records (Tauri vs egui, helper process, ...)
|-- crates/
|   |-- qs-model/               # tree arena, string pool, size totals, queries (no I/O)
|   |-- qs-scan/
|   |   `-- src/
|   |       |-- select.rs       # MFT vs walker choice, fallback reasons (built)
|   |       |-- volume/         # fs type, mount points, SSD/HDD detection per OS
|   |       |-- walker/         # work-stealing pool, TreeBuilder
|   |       `-- dirread/        # windows.rs, macos.rs, linux.rs, portable.rs (std fallback)
|   |-- qs-ntfs/
|   |   |-- src/                # record (fixups, attributes), mft (geometry, run lists), link
|   |   |   `-- live.rs         # Windows-only: volume handle, FSCTL (USN journal to come)
|   |   `-- tests/fixtures/     # a small mkntfs image (fuzz/ to come)
|   |-- qs-proto/               # binary protocol between app and elevated helper
|   |-- qs-treemap/             # squarified layout (sizes in, rectangles out)
|   |-- qs-view/                # nested layout of one folder, pruning, binary frame format
|   |-- qs-advisor/             # scan digest, OpenRouter client, validated cleanup advice (no UI)
|   `-- qs-cli/                 # headless scanner for benchmarks and debugging
|-- apps/
|   |-- desktop/                # Tauri 2 app
|   |   |-- src-tauri/          # tauri.conf.json, capabilities/, src/ (commands, session, elevation)
|   |   |-- src/
|   |   |   |-- lib/treemap/    # WebGL2 renderer, shaders, hit-test, zoom animation, labels
|   |   |   |-- lib/ipc/        # typed command wrappers, binary decoders
|   |   |   `-- lib/components/ # toolbar, breadcrumb, tree table, file-type panel
|   |   |-- package.json
|   |   `-- vite.config.ts
|   `-- mft-helper/             # tiny elevated Windows exe (requireAdministrator manifest)
|-- bench/                      # hyperfine scripts, synthetic tree generators
|-- tests/fixtures/ntfs/        # small generated NTFS images
`-- .github/workflows/          # Windows/macOS/Linux CI and release packaging
```

## 5. Open questions

1. **UI shell:** Tauri 2 + Svelte, with a quick early test of WebGL2 plus
   binary IPC on all three OSes? The fallback is egui + wgpu.
2. **Elevation:** a UAC prompt only when needed, through the helper? Or
   always require admin at launch, like WizTree?
3. **Linux priority:** is Linux as important as Windows and macOS? That
   decides how much the WebKitGTK risk matters.
4. **Build order:**
   - First, `qs-model`, the walker and `qs-cli`, benchmarked against dua
     and gdu.
   - Then the MFT parser and helper, benchmarked against WizTree.
   - Then the treemap test.
   - Then the full UI.

## Sources

- [dua-cli README](https://github.com/Byron/dua-cli) and its
  `crates/dua-lib` source (`lib.rs`, `windows.rs`, `macos/mod.rs`,
  `Cargo.toml`)
- [gdu README](https://github.com/dundee/gdu) and
  [pkg/analyze/parallel.go](https://github.com/dundee/gdu/blob/master/pkg/analyze/parallel.go)
- [Tauri 2.0 release notes (IPC rewrite)](https://v2.tauri.app/blog/tauri-20/)
- [Tauri issue #14963: Bundle Chromium renderer](https://github.com/tauri-apps/tauri/issues/14963)
- [Tauri discussion #8524: WebKitGTK stability](https://github.com/orgs/tauri-apps/discussions/8524)
