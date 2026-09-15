# QuickSpace

A cross-platform (Windows/macOS/Linux) desktop disk space analyzer that
combines WizTree's scan speed with SpaceSniffer's responsive
click-to-drill-down treemap.

On Windows, QuickSpace can read the NTFS Master File Table (MFT) directly
for near-instant scans (requires admin). Everywhere else — and as an
automatic fallback on Windows — it uses a parallelized directory walker
modeled on the techniques behind `dua-cli` and `gdu`.

No implementation yet. See [docs/architecture.md](docs/architecture.md)
for the research summary, scanning architecture and tech stack proposal.
