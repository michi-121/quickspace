//! Scanner selection: which scanner runs, and what it reports about why.

use std::fs;

use qs_scan::{Engine, Fallback, Method, ScanOptions, Strategy, scan};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("qs-select-test-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(path.join("sub")).unwrap();
    fs::write(path.join("sub").join("f"), [0u8; 1000]).unwrap();
    path
}

/// Folders are always walked; on Windows the report says why the MFT wasn't used.
#[test]
fn a_folder_is_walked_and_says_why() {
    let dir = temp_dir("auto");
    let mut seen = Vec::new();
    let result = scan(&dir, &ScanOptions::default(), |_, _, engine| {
        seen.push(engine.clone())
    })
    .unwrap();
    let expected = Engine {
        method: Method::Walk,
        fallback: if cfg!(all(windows, feature = "mft")) {
            Some(Fallback::NotVolumeRoot)
        } else if cfg!(windows) {
            Some(Fallback::Disabled)
        } else {
            None
        },
    };
    assert_eq!(result.engine, expected);
    assert!(seen.iter().all(|e| *e == expected));
    // On Unix a folder counts for what it takes up itself too, as with `du`.
    let sub = if cfg!(unix) {
        fs::metadata(dir.join("sub")).unwrap().len()
    } else {
        0
    };
    assert_eq!(result.tree.node(qs_model::ROOT).size(), 1000 + sub);
    assert_eq!(result.stats.fraction, None);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn forcing_the_walker_gives_no_reason() {
    let dir = temp_dir("walk");
    let options = ScanOptions {
        strategy: Strategy::Walk,
        ..Default::default()
    };
    let result = scan(&dir, &options, |_, _, _| {}).unwrap();
    assert_eq!(result.engine, Engine::WALK);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn requiring_the_mft_fails_instead_of_walking() {
    let dir = temp_dir("mft");
    let options = ScanOptions {
        strategy: Strategy::Mft,
        ..Default::default()
    };
    let err = scan(&dir, &options, |_, _, _| {
        panic!("nothing should be scanned")
    })
    .err()
    .unwrap();
    assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
    fs::remove_dir_all(&dir).unwrap();
}
