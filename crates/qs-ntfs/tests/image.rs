//! Scans `fixtures/testfs1`, a small volume formatted by `mkntfs` and filled
//! through ntfs-3g (see fixtures/README.md), so the parser is checked against
//! another implementation's output rather than only against itself.

use std::collections::BTreeMap;

use qs_model::{Kind, ROOT, Tree};
use qs_ntfs::{Geometry, Options, scan};

fn image() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/testfs1"
    ))
    .unwrap()
}

/// Path below the root -> (kind, logical size, size on disk).
fn flatten(tree: &Tree) -> BTreeMap<String, (Kind, u64, u64)> {
    let root_len = tree.path(ROOT).len();
    (1..tree.len() as u32)
        .map(|id| {
            let n = tree.node(id);
            let path = tree.path_lossy(id)[root_len + 1..].replace('\\', "/");
            (path, (n.kind(), n.size(), n.alloc()))
        })
        .collect()
}

#[test]
fn matches_the_files_mkntfs_and_ntfs3g_wrote() {
    let img = image();
    let geometry = Geometry::from_boot_sector(&img[..512]).unwrap();
    assert_eq!(
        geometry,
        Geometry {
            cluster_size: 512,
            record_size: 1024,
            mft_lcn: 32
        }
    );
    let (tree, stats) = scan(&img, &geometry, b"img", &Options::default(), |_| {}).unwrap();
    tree.validate().unwrap();
    let entries = flatten(&tree);

    use Kind::{Dir, File};
    let expect = [
        ("empty-file", (File, 0, 0)),
        ("file-with-12345", (File, 5, 0)), // resident: no clusters
        ("1000-bytes-file", (File, 1000, 1024)),
        ("sparse-file", (File, 500_005, 1024)), // two clusters actually allocated
        ("many_subdirs", (Dir, 0, 0)),
        ("many_subdirs/1", (Dir, 0, 0)),
        ("many_subdirs/512", (Dir, 0, 0)),
        ("$MFT", (File, 594_944, 601_088)),
        ("$LogFile", (File, 262_144, 262_144)),
        ("$Secure", (File, 0, 262_656)), // all in the named $SDS stream
        ("$BadClus", (File, 0, 0)),      // $Bad spans the volume but uses nothing
        ("$Extend", (Dir, 0, 0)),
        ("$Extend/$ObjId", (File, 0, 0)),
    ];
    for (path, want) in expect {
        assert_eq!(entries.get(path), Some(&want), "{path}");
    }
    assert!(
        !entries.contains_key("."),
        "the root's self-entry is skipped"
    );
    assert_eq!(tree.node(ROOT).children().len(), 16);
    // 7-Zip lists the same image as 17 files and 515 folders (it counts the root).
    assert_eq!((stats.files, stats.dirs), (17, 514));
    assert_eq!(tree.node(ROOT).size(), 1_504_530, "7-Zip's total");
    assert_eq!((stats.bad_records, stats.orphans), (0, 0));
    assert_eq!(stats.records, 581);
}

#[test]
fn rejects_a_volume_that_isnt_ntfs() {
    let mut img = image();
    img[3..11].copy_from_slice(b"EXFAT   ");
    let err = Geometry::from_boot_sector(&img[..512]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn a_cancelled_scan_reports_interrupted() {
    let img = image();
    let geometry = Geometry::from_boot_sector(&img[..512]).unwrap();
    let options = Options {
        cancel: Some(std::sync::Arc::new(true.into())),
        ..Options::default()
    };
    let err = scan(&img, &geometry, b"img", &options, |_| {})
        .err()
        .unwrap();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
}

/// The scanner runs elevated on raw disk bytes: damage may fail the scan or
/// lose entries, but must never panic or produce an inconsistent tree.
#[test]
fn survives_random_corruption_of_the_mft() {
    let clean = image();
    let geometry = Geometry::from_boot_sector(&clean[..512]).unwrap();
    let mft = (geometry.mft_lcn * geometry.cluster_size) as usize;
    let mft_len = 581 * 1024;
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let (mut ok, mut failed) = (0, 0);
    for round in 0..1000 {
        let mut img = clean.clone();
        // A few bytes per round, sometimes fixed up so records still pass
        // their consistency check and the damage reaches the attribute parser.
        // Every fourth round aims at $MFT's own record or the root's, whose
        // damage must fail the scan cleanly rather than lose entries.
        let (start, len) = match round % 4 {
            0 => (mft + [0, 5 * 1024][round / 4 % 2], 1024),
            _ => (mft, mft_len),
        };
        for _ in 0..1 + round % 16 {
            let at = start + (rand() as usize % len);
            img[at] = rand() as u8;
        }
        if round % 2 == 0 {
            refresh_fixups(&mut img[mft..mft + mft_len]);
        }
        match scan(&img, &geometry, b"img", &Options::default(), |_| {}) {
            Ok((tree, _)) => {
                tree.validate()
                    .unwrap_or_else(|e| panic!("round {round}: {e}"));
                ok += 1;
            }
            Err(_) => failed += 1,
        }
    }
    assert!(ok > 0 && failed > 0, "ok={ok} failed={failed}");
}

/// Restores each record's block-end check bytes, so damaged records still
/// pass the update sequence check.
fn refresh_fixups(mft: &mut [u8]) {
    for rec in mft.chunks_exact_mut(1024) {
        if &rec[..4] != b"FILE" {
            continue;
        }
        let usa = u16::from_le_bytes([rec[4], rec[5]]) as usize;
        if usa + 6 > 510 {
            continue;
        }
        let check = [rec[usa], rec[usa + 1]];
        for end in [512, 1024] {
            rec[end - 2..end].copy_from_slice(&check);
        }
    }
}
