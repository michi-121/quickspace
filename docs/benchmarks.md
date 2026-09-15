# Walker benchmarks

Measured 2026-09-15 with `qs-cli` (release build) scanning a whole system
drive. Rerun with `cargo run --release -p qs-cli -- C:\ -n 0 -t <N>`.

## Setup

- **Machine:** Intel i9-13900H laptop (14 cores, 20 logical CPUs), 32 GB
  RAM, on AC power.
- **Disk:** WD SN560 1 TB NVMe. The target was the `C:` NTFS volume with
  944 GB used.
- **Workload:** 3.48M files and 479K folders. 267 folders were unreadable
  because the scan ran without admin rights.
- **Reference:** dua-cli 2.45.0 with default options (it deduplicates hard
  links too). Totals match exactly: 829.2 GiB on disk and 896.5 GiB
  logical.
- **Method:** each tool ran as a separate process with its output
  redirected to a file, timed by wall clock. Runs were interleaved and the
  tables give the median of 3.
- **Cold cache:** this can't be forced without admin rights, so the
  "cold" figure is simply the first scan of the session.

## Results

| Scenario | Time |
|---|---|
| First scan of the session (mostly cold cache), 40 threads | 72.8 s |
| Warm, qs-cli, 10 threads | 9.8 s (6.6-6.8 s in an earlier, cooler session) |
| Warm, qs-cli, 20 threads (default) | 10.0-10.8 s |
| Warm, qs-cli, 40 threads | 10.3 s |
| Warm, dua 2.45 | 20.2 s (10.9 s in the earlier session) |

Warm scaling in the earlier session, one run per thread count:

| Threads | 1 | 4 | 10 | 20 | 40 | 80 |
|---|---|---|---|---|---|---|
| Time | 21.6 s | 8.5 s | 6.6 s | 8.5 s | 9.9 s | 9.1 s |

Memory for 3.96M nodes:
- **Tree:** 240.6 MiB, of which 89.7 MiB are names (about 61 MiB per 1M
  entries).
- **Process peak:** about 600 MB committed and about 400 MB working set,
  using the system allocator. mimalloc doubled both at the same speed, so
  it was dropped.

## Findings

- **The kernel is the bottleneck.** About 92% of CPU time is kernel time
  (for example 71 s kernel vs 4 s user at 10 threads). Timing each
  syscall showed that above ~10 threads, `NtOpenFile` and
  `NtQueryDirectoryFile` slow down in step. Shared locks in NTFS or the
  filter stack are the limit, not the walker.
- **Ideas tried that didn't help:**
  - Opening folders by file ID instead of by name made opens cheaper, but
    the next query got slower by the same amount.
  - Directory buffer sizes from 4 KiB to 256 KiB made no difference.
- **Idea rejected as unsafe:** skipping the final "no more files" query
  when a reply had spare room. In 1,900 of 479K folders, NTFS returned
  more entries after such a reply, so files would have gone missing.
- **Cache state dominates.** Only ~5 GB of RAM was free for the file cache,
  so "warm" results drift between sessions by up to 1.5x. Compare tools
  only within one interleaved series.
- **Hard-link dedupe by file ID is free in practice.** It adds about 0.3 s
  of user CPU and no measurable wall time. Without it, `C:\Windows` reads
  45.7 GiB instead of 36.1 GiB.

## Still to measure

- A true cold-cache scan and its thread scaling. This needs a reboot, or an
  elevated `RAMMap -Et` to empty the standby list first.
- **The MFT scanner on the same volume.** It is built (`qs-ntfs`) but has
  not been run against a live volume yet: that needs an elevated shell,
  which the session it was written in didn't have. To measure and
  cross-check it, in an **administrator** terminal:

  ```sh
  cargo run --release -p qs-cli -- C:\ --mft -n 0     # MFT
  cargo run --release -p qs-cli -- C:\ --walk -n 0    # same volume, walked
  ```

  The MFT totals should come out *higher*: it sees the NTFS metafiles
  (`$MFT`, `$LogFile`, `$Extend\$UsnJrnl`, ...) and every folder, including
  those an unelevated walk can't open. Compare the file and folder counts,
  the totals, and `dua`/WizTree on the same volume.
