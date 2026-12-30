//! Scans generated folder trees and checks the result against a plain
//! single-threaded `std::fs` walk.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use qs_model::{FLAG_SCANNING, Kind, ROOT, Tree};
use qs_scan::ScanOptions;
use qs_scan::walker::scan;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let path = std::env::temp_dir().join(format!("qs-scan-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Deterministic tree: 6 levels, uneven fan-out, files of varied sizes,
/// one very wide folder, empty folders and non-ASCII names.
fn populate(root: &Path) -> usize {
    let mut files = 0;
    let mut stack = vec![(root.to_path_buf(), 0u32, 1u64)];
    while let Some((dir, depth, seed)) = stack.pop() {
        let fan = (seed % 4) as u32 + 1;
        for f in 0..(seed % 7) {
            let size = (seed * 7919 + f * 104_729) % 20_000;
            fs::write(
                dir.join(format!("file-{f}-ü.bin")),
                vec![0u8; size as usize],
            )
            .unwrap();
            files += 1;
        }
        if depth < 5 {
            for d in 0..fan {
                let sub = dir.join(format!("dir-{d}-日本"));
                fs::create_dir(&sub).unwrap();
                stack.push((sub, depth + 1, seed * 31 + d as u64 + 3));
            }
        }
    }
    let wide = root.join("wide");
    fs::create_dir(&wide).unwrap();
    for i in 0..3000 {
        fs::write(wide.join(format!("w{i:05}")), [1u8; 3]).unwrap();
    }
    fs::create_dir(root.join("empty")).unwrap();
    files + 3000
}

/// What a folder takes up itself, without what is in it: counted on Unix, as
/// `du` does; Windows reports nothing for it.
fn own_size(dir: &Path) -> u64 {
    if cfg!(unix) {
        fs::metadata(dir).unwrap().len()
    } else {
        0
    }
}

/// Relative path -> (is_dir, logical size of the subtree) from a naive walk,
/// and the size of it all.
fn reference(root: &Path) -> (BTreeMap<PathBuf, (bool, u64)>, u64) {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, (bool, u64)>) -> u64 {
        let mut total = 0;
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            let rel = entry.path().strip_prefix(root).unwrap().to_path_buf();
            let size = if meta.is_dir() {
                own_size(&entry.path()) + walk(root, &entry.path(), out)
            } else {
                meta.len()
            };
            out.insert(rel, (meta.is_dir(), size));
            total += size;
        }
        total
    }
    let mut out = BTreeMap::new();
    let total = walk(root, root, &mut out);
    (out, total)
}

fn flatten(tree: &Tree) -> BTreeMap<PathBuf, (bool, u64)> {
    let root_len = tree.path(ROOT).len();
    (1..tree.len() as u32)
        .map(|id| {
            let path = tree.path_lossy(id);
            let rel = PathBuf::from(path[root_len..].trim_start_matches(std::path::MAIN_SEPARATOR));
            let node = tree.node(id);
            (rel, (node.kind() == Kind::Dir, node.size()))
        })
        .collect()
}

#[test]
fn matches_reference_walk_at_every_thread_count() {
    let dir = TempDir::new("reference");
    let files = populate(&dir.0);
    let (expected, total) = reference(&dir.0);

    for threads in [1, 2, 7, 40] {
        let result = scan(
            &dir.0,
            &ScanOptions {
                threads,
                ..Default::default()
            },
            |partial, _| partial.validate().unwrap(),
        )
        .unwrap();
        result.tree.validate().unwrap();
        assert!(
            result
                .tree
                .nodes()
                .iter()
                .all(|n| n.flags() & FLAG_SCANNING == 0),
            "a finished tree has no folder left scanning"
        );
        assert_eq!(result.stats.files as usize, files, "threads={threads}");
        assert_eq!(result.stats.unreadable_dirs, 0);
        assert_eq!(flatten(&result.tree), expected, "threads={threads}");
        assert_eq!(result.tree.node(ROOT).size(), total);
    }
}

#[test]
fn children_are_contiguous_and_numbered_after_their_parent() {
    let dir = TempDir::new("layout");
    populate(&dir.0);
    let tree = scan(
        &dir.0,
        &ScanOptions {
            threads: 8,
            ..Default::default()
        },
        |_, _| {},
    )
    .unwrap()
    .tree;
    for id in 0..tree.len() as u32 {
        for child in tree.node(id).children() {
            assert!(child > id);
            assert_eq!(tree.parent(child), Some(id));
        }
    }
}

#[test]
fn rejects_a_file_as_root() {
    let dir = TempDir::new("file-root");
    let file = dir.0.join("f");
    fs::write(&file, b"x").unwrap();
    assert!(scan(&file, &ScanOptions::default(), |_, _| {}).is_err());
    assert!(scan(&dir.0.join("missing"), &ScanOptions::default(), |_, _| {}).is_err());
}

#[test]
fn a_cancelled_scan_stops_and_reports_interrupted() {
    let dir = TempDir::new("cancel");
    populate(&dir.0);
    let options = ScanOptions {
        threads: 4,
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    let err = scan(&dir.0, &options, |_, _| {}).err().unwrap();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
}

#[cfg(windows)]
#[test]
fn junctions_are_recorded_but_not_followed() {
    let dir = TempDir::new("junction");
    let target = dir.0.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("big"), vec![0u8; 50_000]).unwrap();
    let junction = dir.0.join("loop");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&dir.0)
        .output()
        .unwrap();
    assert!(status.status.success(), "mklink /J failed: {status:?}");

    let result = scan(&dir.0, &ScanOptions::default(), |_, _| {}).unwrap();
    let tree = &result.tree;
    let link = tree
        .node(ROOT)
        .children()
        .find(|&c| tree.name(c) == b"loop")
        .unwrap();
    assert_eq!(tree.node(link).kind(), Kind::Link);
    assert_eq!(tree.node(link).children().len(), 0);
    assert_eq!(tree.node(ROOT).size(), 50_000);
    assert_eq!(result.stats.dirs, 1);
    fs::remove_dir(&junction).unwrap();
}

/// Needs a filesystem with reliable file identities: NTFS on Windows (the
/// default temp dir), any local filesystem on Unix.
#[test]
fn hard_links_count_once() {
    let dir = TempDir::new("hardlinks");
    let sub = dir.0.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(dir.0.join("big"), vec![0u8; 50_000]).unwrap();
    fs::hard_link(dir.0.join("big"), sub.join("big-again")).unwrap();
    fs::hard_link(dir.0.join("big"), sub.join("big-thrice")).unwrap();
    fs::write(sub.join("small"), vec![0u8; 700]).unwrap();

    let result = scan(
        &dir.0,
        &ScanOptions {
            threads: 4,
            ..Default::default()
        },
        |_, _| {},
    )
    .unwrap();
    let tree = &result.tree;
    tree.validate().unwrap();
    assert_eq!(tree.node(ROOT).size(), 50_700 + own_size(&sub));
    let dups = tree
        .nodes()
        .iter()
        .filter(|n| n.flags() & qs_model::FLAG_HARDLINK_DUP != 0)
        .count();
    assert_eq!(dups, 2);
    assert_eq!(result.stats.files, 4);
}

#[cfg(unix)]
#[test]
fn symlinks_are_recorded_but_not_followed() {
    let dir = TempDir::new("symlinks");
    fs::write(dir.0.join("big"), vec![0u8; 50_000]).unwrap();
    std::os::unix::fs::symlink(&dir.0, dir.0.join("loop")).unwrap();

    let result = scan(&dir.0, &ScanOptions::default(), |_, _| {}).unwrap();
    let tree = &result.tree;
    let link = tree
        .node(ROOT)
        .children()
        .find(|&c| tree.name(c) == b"loop")
        .unwrap();
    assert_eq!(tree.node(link).kind(), Kind::Link);
    assert_eq!(result.stats.dirs, 0);
    let files: u64 = tree
        .node(ROOT)
        .children()
        .filter(|&c| tree.node(c).kind() == Kind::File)
        .map(|c| tree.node(c).size())
        .sum();
    assert_eq!(files, 50_000);
}
