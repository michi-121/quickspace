# QuickSpace

A cross-platform (Windows/macOS/Linux) desktop disk space analyzer that
combines WizTree's scan speed with SpaceSniffer's responsive
click-to-drill-down treemap.

On Windows, QuickSpace can read the NTFS Master File Table (MFT) directly
for near-instant scans (requires admin). Everywhere else — and as an
automatic fallback on Windows — it uses a parallelized directory walker
modeled on the techniques behind `dua-cli` and `gdu`.

See [docs/architecture.md](docs/architecture.md) for the research summary,
scanning architecture and tech stack proposal.

## Status

Implemented so far:
- `crates/qs-model`: the flat in-memory tree.
- `crates/qs-scan`: the parallel walker. Windows uses a fast path through
  the NT directory APIs; Linux and macOS use a `std::fs` baseline.
- `crates/qs-treemap`: the squarified treemap layout (sizes in, rectangles
  out; no file system or UI code).
- `crates/qs-cli`: a headless test harness.

Not started: the MFT scanner and the UI. Scan timings are in
[docs/benchmarks.md](docs/benchmarks.md).

```sh
cargo test --workspace
cargo run --release -p qs-cli -- C:\ --top 20      # or any folder
cargo run --release -p qs-cli -- --help
cargo run -p qs-treemap --example render -- --open   # treemap layout preview page
```
