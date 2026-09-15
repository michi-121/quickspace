//! Parallel directory walker: the scanner for every OS and filesystem.
//!
//! One directory is one job on a work-stealing [`Pool`]. A job:
//! 1. opens the directory (relative to its parent where the OS allows),
//! 2. lists it in bulk,
//! 3. reserves a contiguous block of node ids for the entries from a shared
//!    atomic counter, so each folder's children are adjacent in the tree and
//!    always numbered after the folder itself,
//! 4. sends the listing to the builder, and only *then* queues jobs for the
//!    subdirectories.
//!
//! Step 4's order means the builder always receives a folder's listing before
//! any listing inside it, so it can add totals up the ancestor chain as each
//! batch arrives and the tree is consistent at every progress report. The
//! same order lets it track which folders are finished: each queued
//! subdirectory is sent with [`FLAG_SCANNING`], and the builder clears it
//! bottom-up once a folder's listing and all its subdirectories are in. The
//! builder (the calling thread) is the only writer; workers share nothing but
//! the queues, the id counter and the channel.

mod pool;

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use qs_model::{FLAG_HARDLINK_DUP, FLAG_READ_ERROR, FLAG_SCANNING, Kind, NodeId, ROOT, Tree};

use crate::dirread::{self, Child, Ctx, Dir, FileKey, Listing, Reader};
use crate::select::{Engine, Strategy};
use pool::Pool;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug)]
pub struct ScanOptions {
    /// Worker threads. Spinning disks want 1-2.
    pub threads: usize,
    /// Set from any thread to stop the scan: folders not yet listed are
    /// skipped, and [`scan`] returns [`io::ErrorKind::Interrupted`] soon after.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Which scanner [`crate::scan`] may use. The walker itself ignores it.
    pub strategy: Strategy,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            threads: default_threads(),
            cancel: None,
            strategy: Strategy::Auto,
        }
    }
}

/// One thread per logical CPU. Measured on Windows/NTFS (20 logical CPUs,
/// NVMe, warm cache), throughput peaks near half that and more threads only
/// add kernel lock contention; gdu's 2x helps nothing there. Cold scans are
/// I/O-bound and may prefer more, so this sits in between until measured.
pub fn default_threads() -> usize {
    thread::available_parallelism().map_or(8, |n| n.get())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ScanStats {
    /// Everything that isn't a folder: files, links, devices.
    pub files: u64,
    pub dirs: u64,
    /// Folders that couldn't be opened or fully listed (e.g. access denied).
    pub unreadable_dirs: u64,
    pub elapsed: Duration,
    /// Share of the work done, 0 to 1, for scanners that can know it (the
    /// MFT reader: records read). The walker can't: None.
    pub fraction: Option<f32>,
}

pub struct Scan {
    pub tree: Tree,
    pub stats: ScanStats,
    pub engine: Engine,
}

/// Scans the folder at `path`. `progress` is called on this thread about
/// 10 times a second with the partial tree, whose totals are already
/// consistent for everything listed so far; folders that may still grow
/// carry [`FLAG_SCANNING`].
pub fn scan(
    path: &Path,
    options: &ScanOptions,
    mut progress: impl FnMut(&Tree, &ScanStats),
) -> io::Result<Scan> {
    let start = Instant::now();
    if !std::fs::metadata(path)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{} is not a folder", path.display()),
        ));
    }
    let (root, ctx) = dirread::open_root(path)?;
    let cancelled = || {
        options
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    };
    let threads = options.threads.max(1);
    let (pool, locals) = Pool::new(threads);
    let next_id = AtomicU64::new(ROOT as u64 + 1);
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut builder = Builder::new(path);

    Walker::new(&ctx, &next_id, tx.clone()).visit(ROOT, Ok(root), |job| pool.inject(job));

    thread::scope(|s| {
        for (me, local) in locals.into_iter().enumerate() {
            let mut walker = Walker::new(&ctx, &next_id, tx.clone());
            let pool = &pool;
            thread::Builder::new()
                .name(format!("qs-walk-{me}"))
                .spawn_scoped(s, move || {
                    pool.run(me, &local, |job: Job| {
                        // Dropping the job skips the folder and everything below it.
                        if cancelled() {
                            return;
                        }
                        let dir = dirread::open(job.child);
                        walker.visit(job.node, dir, |child| pool.push(&local, child));
                    })
                })
                .expect("failed to spawn walker thread");
        }
        drop(tx);
        builder.run(&rx, start, &mut progress);
    });
    if cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "scan cancelled"));
    }

    let Builder {
        mut tree,
        mut stats,
        unfinished,
        ..
    } = builder;
    debug_assert_eq!(tree.len() as u64, next_id.load(Ordering::SeqCst));
    debug_assert!(unfinished.is_empty() && tree.node(ROOT).flags() & FLAG_SCANNING == 0);
    tree.shrink_to_fit();
    stats.elapsed = start.elapsed();
    Ok(Scan {
        tree,
        stats,
        engine: Engine::WALK,
    })
}

struct Job {
    node: NodeId,
    child: Child,
}

struct Batch {
    dir: NodeId,
    first: NodeId,
    listing: Listing,
    incomplete: bool,
}

/// Per-thread listing state.
struct Walker<'a> {
    reader: Reader,
    listing: Listing,
    subdirs: Vec<(u32, Child)>,
    next_id: &'a AtomicU64,
    tx: Sender<Batch>,
}

impl<'a> Walker<'a> {
    fn new(ctx: &Ctx, next_id: &'a AtomicU64, tx: Sender<Batch>) -> Walker<'a> {
        Walker {
            reader: Reader::new(ctx),
            listing: Listing::default(),
            subdirs: Vec::new(),
            next_id,
            tx,
        }
    }

    fn visit(&mut self, node: NodeId, dir: io::Result<Dir>, mut queue: impl FnMut(Job)) {
        let incomplete = match dir {
            Ok(dir) => self
                .reader
                .read(dir, &mut self.listing, &mut self.subdirs)
                .is_err(),
            Err(_) => true,
        };
        for &(index, _) in &self.subdirs {
            self.listing.entries[index as usize].flags |= FLAG_SCANNING;
        }
        let count = self.listing.entries.len() as u64;
        let first = self.next_id.fetch_add(count, Ordering::Relaxed);
        assert!(
            first + count <= u32::MAX as u64 + 1,
            "tree exceeds u32::MAX nodes"
        );
        let first = first as NodeId;
        let batch = Batch {
            dir: node,
            first,
            listing: self.listing.take_exact(),
            incomplete,
        };
        // Must precede queueing the children; see the module docs. Sending
        // only fails if the builder is gone, and then nothing matters.
        let _ = self.tx.send(batch);
        for (index, child) in self.subdirs.drain(..) {
            queue(Job {
                node: first + index,
                child,
            });
        }
    }
}

struct Builder {
    tree: Tree,
    stats: ScanStats,
    /// On NTFS this holds every file's ID (millions), so it uses a cheap hash.
    seen_links: HashSet<FileKey, BuildHasherDefault<KeyHasher>>,
    /// Listed folders that still have unfinished subdirectories, and how many.
    unfinished: HashMap<NodeId, u32, BuildHasherDefault<KeyHasher>>,
}

/// FxHash-style multiply-rotate hash. File IDs and inodes are not attacker-chosen.
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&b| self.write_u64(b as u64));
    }

    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }

    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

impl Builder {
    fn new(path: &Path) -> Builder {
        // Absolute and separator-normalized, so "." or "C:/x" display usefully.
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let mut tree = Tree::new(path.as_os_str().as_encoded_bytes());
        tree.set_flags(ROOT, FLAG_SCANNING);
        Builder {
            tree,
            stats: ScanStats::default(),
            seen_links: HashSet::default(),
            unfinished: HashMap::default(),
        }
    }

    fn run(
        &mut self,
        rx: &Receiver<Batch>,
        start: Instant,
        progress: &mut impl FnMut(&Tree, &ScanStats),
    ) {
        let mut next_report = start + PROGRESS_INTERVAL;
        loop {
            match rx.recv_deadline(next_report) {
                Ok(batch) => {
                    self.apply(batch);
                    rx.try_iter().take(4096).for_each(|batch| self.apply(batch));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            let now = Instant::now();
            if now >= next_report {
                self.stats.elapsed = now - start;
                progress(&self.tree, &self.stats);
                next_report = now + PROGRESS_INTERVAL;
            }
        }
    }

    fn apply(&mut self, mut batch: Batch) {
        let entries = &mut batch.listing.entries;
        for &(index, key) in &batch.listing.links {
            if !self.seen_links.insert(key) {
                let e = &mut entries[index as usize];
                e.size = 0;
                e.alloc = 0;
                e.flags |= FLAG_HARDLINK_DUP;
            }
        }
        let (mut dirs, mut queued) = (0u64, 0u32);
        for e in entries.iter() {
            dirs += (e.kind == Kind::Dir) as u64;
            queued += (e.flags & FLAG_SCANNING != 0) as u32;
        }
        self.stats.dirs += dirs;
        self.stats.files += entries.len() as u64 - dirs;
        self.tree
            .attach_children(batch.dir, batch.first, entries, &batch.listing.names);
        if batch.incomplete {
            self.tree.set_flags(batch.dir, FLAG_READ_ERROR);
            self.stats.unreadable_dirs += 1;
        }
        if queued > 0 {
            self.unfinished.insert(batch.dir, queued);
        } else {
            self.finish(batch.dir);
        }
    }

    /// Clears [`FLAG_SCANNING`] from `dir`, then from each ancestor whose
    /// last unfinished subdirectory that was.
    fn finish(&mut self, mut dir: NodeId) {
        loop {
            self.tree.clear_flags(dir, FLAG_SCANNING);
            let Some(parent) = self.tree.parent(dir) else {
                return;
            };
            let left = self
                .unfinished
                .get_mut(&parent)
                .expect("a folder's listing arrives before its subdirectories'");
            *left -= 1;
            if *left > 0 {
                return;
            }
            self.unfinished.remove(&parent);
            dir = parent;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A listing of (name, is_dir) entries, with every folder queued the way
    /// `Walker::visit` queues them.
    fn batch(dir: NodeId, first: NodeId, entries: &[(&str, bool)]) -> Batch {
        let mut listing = Listing::default();
        for &(name, is_dir) in entries {
            let start = listing.names.len();
            listing.names.extend_from_slice(name.as_bytes());
            match is_dir {
                true => listing.push(start, Kind::Dir, FLAG_SCANNING, 0, 0),
                false => listing.push(start, Kind::File, 0, 100, 4096),
            };
        }
        Batch {
            dir,
            first,
            listing,
            incomplete: false,
        }
    }

    #[test]
    fn folders_finish_bottom_up_once_their_whole_subtree_is_in() {
        let scanning = |b: &Builder| {
            (0..b.tree.len() as NodeId)
                .filter(|&id| b.tree.node(id).flags() & FLAG_SCANNING != 0)
                .collect::<Vec<_>>()
        };
        // root/{a/{a1/{x}, y}, b/, z}
        let mut b = Builder::new(Path::new("root"));
        assert_eq!(scanning(&b), [ROOT]);
        b.apply(batch(ROOT, 1, &[("a", true), ("b", true), ("z", false)]));
        assert_eq!(scanning(&b), [ROOT, 1, 2]);
        b.apply(batch(1, 4, &[("a1", true), ("y", false)]));
        assert_eq!(scanning(&b), [ROOT, 1, 2, 4]);
        b.apply(batch(2, 6, &[]));
        assert_eq!(
            scanning(&b),
            [ROOT, 1, 4],
            "an empty folder is done at once"
        );
        b.tree.validate().unwrap();
        b.apply(batch(4, 6, &[("x", false)]));
        assert_eq!(scanning(&b), [], "a1 finishes a, which finishes the root");
        assert!(b.unfinished.is_empty());
        b.tree.validate().unwrap();
        assert_eq!(b.tree.node(ROOT).alloc(), 3 * 4096);
    }
}
