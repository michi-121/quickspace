# QuickSpace

A cross-platform (Windows/macOS/Linux) desktop disk space analyzer that
combines WizTree's scan speed with SpaceSniffer's responsive
click-to-drill-down treemap.

On Windows, QuickSpace reads the NTFS Master File Table (MFT) directly for
near-instant scans of a whole drive; this needs administrator rights.
Everywhere else — and as an automatic fallback on Windows, for folders,
non-NTFS drives, unelevated runs and any MFT failure — it uses a
parallelized directory walker modeled on the techniques behind `dua-cli` and
`gdu`.

See [docs/architecture.md](docs/architecture.md) for the research summary,
scanning architecture and tech stack proposal.

## Status

Implemented so far:
- `crates/qs-model`: the flat in-memory tree, and the one table of file types
  (by extension, or by the cache or `.git` folder a file sits in) that the
  treemap's colours and the advisor share.
- `crates/qs-scan`: the parallel walker, plus the choice between scanners.
  Windows uses a fast path through the NT directory APIs; Linux and macOS
  use a `std::fs` baseline.
- `crates/qs-ntfs`: the NTFS MFT scanner. Reading the Master File Table in
  bulk replaces millions of directory listings. It is used for a whole NTFS
  drive when QuickSpace runs as administrator, and the walker scans
  everything else. Its parser reads any byte source, so it is tested against
  an `mkntfs` disk image on every OS.
- `crates/qs-treemap`: the squarified treemap layout (sizes in, rectangles
  out; no file system or UI code).
- `crates/qs-view`: the nested treemap of one folder, pruned to screen size
  and packed as a binary frame for the UI.
- `crates/qs-advisor`: cleanup advice from a model on
  [OpenRouter](https://openrouter.ai). It boils a scanned tree down to a
  digest of a few hundred numbered items (largest folders and files, names
  that match known reclaimable patterns such as caches, `node_modules` and
  temp folders, possible duplicates, file ages, and for each folder what kinds
  of file it holds and its biggest entries), sends it as a structured-output
  request, and holds
  the answer to the digest: the model names items by id, protected system paths
  can't be recommended for deletion, and unusable answers are errors. The
  account name and email addresses are replaced before anything is sent.
- `crates/qs-cli`: a headless test harness.
- `apps/desktop`: the Tauri 2 + Svelte 5 app. Scan a folder, watch the
  treemap grow live, click a folder to zoom onto it (its subfolders open up
  inside it, on the same page) and click it again once it fills the window to
  open it as a page of its own (a layout of the in-memory subtree, no
  rescan), breadcrumbs and Backspace to go back up, hover for
  name, path and size. While a scan runs, folders not yet finished are
  striped and their totals read "so far", and colours stay put as sizes
  change. The footer says which scanner ran, and why, when the MFT wasn't
  used. The **Advice** panel asks a model what could be cleaned up, with
  Reveal, Show in treemap and Move to Recycle Bin (through the usual
  confirmation) on each recommendation. The answer comes from the
  user's own Claude Code on the same computer (their Claude subscription) or
  from OpenRouter with their own key, which is saved in the system credential
  store; the first analysis with either shows the exact text that will be sent
  and asks. Verified on Windows so far.

Not started: the elevated helper process (today an MFT scan needs the whole
app to run as administrator), skipping unused MFT records via `$MFT:$BITMAP`,
and replaying the USN journal. Scan timings are in
[docs/benchmarks.md](docs/benchmarks.md); the MFT scanner isn't measured yet.

```sh
cargo test --workspace
cargo run --release -p qs-cli -- C:\ --top 20      # or any folder
cargo run --release -p qs-cli -- C:\ --mft -n 0    # MFT only (needs admin)
cargo run --release -p qs-cli -- C:\ --walk -n 0   # walk only, to compare
cargo run --release -p qs-cli -- C:\ -n 0 --layout 1920x1080   # time treemap frames
cargo run --release -p qs-cli -- --help
cargo run -p qs-treemap --example render -- --open   # treemap layout preview page
cargo run --release -p qs-advisor --example digest -- C:\Users --redact   # what the advisor would send
cargo test -p qs-advisor --test live -- --ignored    # real OpenRouter checks (network, no key)
cd apps/desktop && npm run check && npm test         # the page
```

The desktop app needs Node.js 20+ and the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) (on
Windows: the MSVC build tools and WebView2, which Windows 11 ships):

```sh
cd apps/desktop
npm install
npm run tauri dev                       # debug build with hot reload
npm run tauri dev -- -- C:\Users        # ...scanning a folder at launch
npx tauri build --no-bundle             # release exe in target/release
```

Layouts are timed in the status bar. Debug builds of the Rust side are
much slower than release builds, so judge responsiveness on a release build.
