//! NTFS scanner: reads the Master File Table in bulk and builds a
//! [`qs_model::Tree`] of the whole volume.
//!
//! Every file and folder on NTFS has a fixed-size record in `$MFT` holding
//! its names (each with its parent folder's record number) and its streams'
//! sizes. Reading that table in large sequential chunks replaces millions of
//! directory listings (docs/architecture.md §1.1). The pipeline:
//!
//! 1. [`Mft::locate`](mft::Mft): record 0 describes where `$MFT` itself lives.
//! 2. One reader thread reads the MFT in [`CHUNK_BYTES`] chunks, in order.
//! 3. Parser threads apply each record's fixups and keep only names, sizes and
//!    folder/link flags ([`record`]).
//! 4. The calling thread merges chunks as they come, reports progress, then
//!    links names to parents and builds the tree ([`link`]).
//!
//! The parser only sees a [`ReadAt`] byte source, so it runs (and is tested)
//! on image files on any OS. Only [`live`], which opens a mounted volume,
//! is Windows-specific; it needs an elevated process.
//!
//! Sizes match the walker's conventions: a file's logical size is its unnamed
//! stream, its size on disk is the clusters used by all its streams (so WOF/
//! CompactOS files and alternate data streams count correctly), resident data
//! uses no clusters, folders have no size of their own, and a file with
//! several hard links counts once. Unlike the walker, the NTFS metafiles
//! (`$MFT`, `$LogFile`, `$Extend\$UsnJrnl`, ...) appear in the root, so totals
//! come much closer to the volume's used space.
//!
//! Not yet done: skipping unused stretches of the MFT via `$MFT:$BITMAP`, and
//! replaying the USN journal for changes made while the scan ran.

mod io;
mod link;
#[cfg(windows)]
pub mod live;
mod mft;
mod record;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::RecvTimeoutError;
use qs_model::Tree;

use crate::io::AlignedBuf;
pub use crate::io::ReadAt;
pub use crate::link::Stats;
use crate::link::Table;
pub use crate::mft::Geometry;
use crate::mft::{Mft, invalid};
use crate::record::Parsed;

/// MFT bytes per read. Large enough for sequential throughput, small enough
/// that the few chunks in flight at once stay well under a gigabyte.
const CHUNK_BYTES: u64 = 4 << 20;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Parsing is cheap next to reading; more threads than this only add overhead.
const MAX_PARSERS: usize = 8;

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Parser threads (at most 8 are used); 0 picks for you.
    pub threads: usize,
    /// Set from any thread to stop; [`scan`] then returns
    /// [`std::io::ErrorKind::Interrupted`].
    pub cancel: Option<Arc<AtomicBool>>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    /// MFT records read so far, out of `total`.
    pub records: u64,
    pub total: u64,
    /// In-use file and folder records seen so far. The tree's counts differ
    /// a little (hard links, orphans).
    pub files: u64,
    pub dirs: u64,
    pub elapsed: Duration,
}

struct Chunk {
    first: u64,
    count: usize,
    buf: AlignedBuf,
}

/// Scans the NTFS volume readable through `volume`. `root_name` names the
/// tree's root (e.g. `C:\`). `progress` is called on this thread about 10
/// times a second while the MFT is read; the tree is built after that.
///
/// Fails with `InvalidData` if the volume isn't NTFS or its MFT is damaged
/// beyond occasional torn records.
pub fn scan<R: ReadAt + ?Sized>(
    volume: &R,
    geometry: &Geometry,
    root_name: &[u8],
    options: &Options,
    progress: impl FnMut(&Progress),
) -> std::io::Result<(Tree, Stats)> {
    scan_in_chunks(volume, geometry, root_name, options, CHUNK_BYTES, progress)
}

fn scan_in_chunks<R: ReadAt + ?Sized>(
    volume: &R,
    geometry: &Geometry,
    root_name: &[u8],
    options: &Options,
    chunk_bytes: u64,
    mut progress: impl FnMut(&Progress),
) -> std::io::Result<(Tree, Stats)> {
    let start = Instant::now();
    let geometry = geometry.validated()?;
    let mft = Mft::locate(volume, &geometry)?;
    let total = mft.records;
    if total > u32::MAX as u64 {
        return Err(invalid("the MFT has more than 4 billion records"));
    }
    let record_size = geometry.record_size as usize;
    let chunk_records = (chunk_bytes as usize / record_size).max(1);
    let parsers = match options.threads {
        0 => thread::available_parallelism().map_or(4, |n| n.get()),
        n => n,
    }
    .clamp(1, MAX_PARSERS);
    let cancelled = || {
        options
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    };

    let stop = AtomicBool::new(false);
    let failure = Mutex::new(None);
    let fail = |e: std::io::Error| {
        failure.lock().unwrap().get_or_insert(e);
        stop.store(true, Ordering::Relaxed);
    };
    // Bounded both ways, so at most ~3 chunks per parser exist at a time.
    let (chunk_tx, chunk_rx) = crossbeam_channel::bounded::<Chunk>(parsers);
    let (done_tx, done_rx) = crossbeam_channel::bounded::<(Parsed, Chunk)>(parsers);
    let (free_tx, free_rx) = crossbeam_channel::unbounded::<AlignedBuf>();
    let mut table = Table::new(total as usize);
    let mut stats = Stats {
        records: total,
        ..Stats::default()
    };
    let mut report = Progress {
        total,
        ..Progress::default()
    };

    thread::scope(|s| {
        let (mft, stop, fail) = (&mft, &stop, &fail);
        thread::Builder::new()
            .name("qs-mft-read".into())
            .spawn_scoped(s, move || {
                for first in (0..total).step_by(chunk_records) {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let count = (total - first).min(chunk_records as u64) as usize;
                    let mut buf = free_rx
                        .try_recv()
                        .unwrap_or_else(|_| AlignedBuf::new(chunk_records * record_size));
                    let bytes = &mut buf[..count * record_size];
                    if let Err(e) = mft.read(volume, first * record_size as u64, bytes) {
                        fail(e);
                        break;
                    }
                    if chunk_tx.send(Chunk { first, count, buf }).is_err() {
                        break;
                    }
                }
            })
            .expect("failed to spawn MFT reader thread");
        for me in 0..parsers {
            let (chunk_rx, done_tx) = (chunk_rx.clone(), done_tx.clone());
            thread::Builder::new()
                .name(format!("qs-mft-parse-{me}"))
                .spawn_scoped(s, move || {
                    for mut chunk in chunk_rx {
                        if stop.load(Ordering::Relaxed) {
                            continue;
                        }
                        let mut parsed = Parsed::default();
                        for i in 0..chunk.count {
                            let rec = &mut chunk.buf[i * record_size..(i + 1) * record_size];
                            parsed.record((chunk.first + i as u64) as u32, rec);
                        }
                        if done_tx.send((parsed, chunk)).is_err() {
                            break;
                        }
                    }
                })
                .expect("failed to spawn MFT parser thread");
        }
        drop((chunk_rx, done_tx));

        let mut next_report = start + PROGRESS_INTERVAL;
        loop {
            match done_rx.recv_deadline(next_report) {
                Ok((parsed, chunk)) => {
                    // After a stop, keep draining so no sender blocks forever.
                    if !stop.load(Ordering::Relaxed) {
                        if let Err(e) = table.merge(&parsed) {
                            fail(e);
                        }
                        report.records += chunk.count as u64;
                        report.files += parsed.files;
                        report.dirs += parsed.dirs;
                        stats.bad_records += parsed.bad;
                    }
                    let _ = free_tx.send(chunk.buf);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if cancelled() {
                stop.store(true, Ordering::Relaxed);
            }
            let now = Instant::now();
            if now >= next_report && !stop.load(Ordering::Relaxed) {
                report.elapsed = now - start;
                progress(&report);
                next_report = now + PROGRESS_INTERVAL;
            }
        }
    });

    if cancelled() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "scan cancelled",
        ));
    }
    if let Some(e) = failure.into_inner().unwrap() {
        return Err(e);
    }
    // A live volume tears a few records mid-write; many more means corruption.
    if stats.bad_records > 1000 && stats.bad_records > total / 100 {
        return Err(invalid(&format!(
            "{} of {total} MFT records are damaged",
            stats.bad_records
        )));
    }
    table.apply_extensions()?;
    let tree = table.build(root_name, &mut stats)?;
    Ok((tree, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunking_and_thread_count_dont_change_the_tree() {
        let img = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/testfs1"
        ))
        .unwrap();
        let geometry = Geometry::from_boot_sector(&img[..512]).unwrap();
        let run = |chunk_bytes, threads| {
            let options = Options {
                threads,
                ..Options::default()
            };
            let mut reports = 0;
            let (tree, _) = scan_in_chunks(&img, &geometry, b"img", &options, chunk_bytes, |p| {
                assert!(p.records <= p.total);
                reports += 1;
            })
            .unwrap();
            tree.validate().unwrap();
            let mut rows: Vec<_> = (0..tree.len() as u32)
                .map(|id| (tree.path(id), tree.node(id).size(), tree.node(id).alloc()))
                .collect();
            rows.sort();
            rows
        };
        let reference = run(CHUNK_BYTES, 1);
        // 3 KiB chunks: 3 records each, 194 chunks, out-of-order merges.
        for threads in [1, 3, 8] {
            assert_eq!(run(3 << 10, threads), reference, "threads={threads}");
        }
    }
}
