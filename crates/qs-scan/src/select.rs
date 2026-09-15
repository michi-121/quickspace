//! Picks the scanner: the NTFS MFT reader or the directory walker.
//!
//! [`scan`] reads the MFT when all of these hold, and walks otherwise:
//! 1. Windows, built with the `mft` feature (on by default);
//! 2. the target is the root of a volume (an MFT scan covers the whole volume);
//! 3. the volume is a local disk ...
//! 4. ... formatted NTFS;
//! 5. the process is elevated (the volume device only opens for administrators).
//!
//! If the MFT scan then fails anyway (the device won't open, the MFT is
//! damaged), the walker scans the target instead. Every progress report and
//! the finished [`Scan`] carry an [`Engine`] saying which scanner ran and,
//! for the walker, why the MFT wasn't used, so a UI can say so.

use std::fmt;
use std::io;
use std::path::Path;

use qs_model::Tree;

use crate::walker::{self, Scan, ScanOptions, ScanStats};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Read the NTFS Master File Table.
    Mft,
    /// Listed folder by folder.
    Walk,
}

/// Why a walk ran instead of an MFT scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// Built without the `mft` feature.
    Disabled,
    /// The target is a folder, not a whole volume.
    NotVolumeRoot,
    /// A network, optical or unknown drive.
    NotLocal,
    /// The volume's filesystem, e.g. `exFAT` or `ReFS`.
    NotNtfs(String),
    NotElevated,
    /// The MFT scan was attempted and failed with this error.
    Failed(String),
}

impl Fallback {
    /// A stable identifier for UIs: `disabled`, `folder`, `not_local`,
    /// `not_ntfs`, `not_elevated` or `failed`.
    pub fn code(&self) -> &'static str {
        match self {
            Fallback::Disabled => "disabled",
            Fallback::NotVolumeRoot => "folder",
            Fallback::NotLocal => "not_local",
            Fallback::NotNtfs(_) => "not_ntfs",
            Fallback::NotElevated => "not_elevated",
            Fallback::Failed(_) => "failed",
        }
    }
}

impl fmt::Display for Fallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fallback::Disabled => write!(f, "this build doesn't include MFT scanning"),
            Fallback::NotVolumeRoot => write!(f, "MFT scans read whole drives; folders are walked"),
            Fallback::NotLocal => write!(f, "MFT scans only work on local drives"),
            Fallback::NotNtfs(fs) => write!(f, "MFT scans only work on NTFS; this drive is {fs}"),
            Fallback::NotElevated => write!(f, "MFT scans need administrator rights"),
            Fallback::Failed(e) => write!(f, "the MFT scan failed: {e}"),
        }
    }
}

/// Which scanner produced a tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Engine {
    pub method: Method,
    /// Set when the walker ran although an MFT scan was considered. None for
    /// MFT scans, forced walks, and platforms without an MFT.
    pub fallback: Option<Fallback>,
}

impl Engine {
    pub const WALK: Engine = Engine {
        method: Method::Walk,
        fallback: None,
    };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Strategy {
    /// The MFT when possible, else the walker.
    #[default]
    Auto,
    /// Always the walker.
    Walk,
    /// Only the MFT: fail instead of walking.
    Mft,
}

/// Scans `path` with the best available scanner (see the module docs).
/// `progress` is called on this thread about 10 times a second with the
/// partial tree, its stats and the scanner currently running. An MFT scan
/// can't show a partial tree: until it finishes, the tree is just the root.
pub fn scan(
    path: &Path,
    options: &ScanOptions,
    mut progress: impl FnMut(&Tree, &ScanStats, &Engine),
) -> io::Result<Scan> {
    let fallback = match options.strategy {
        Strategy::Walk => None,
        Strategy::Auto | Strategy::Mft => match try_mft(path, options, &mut progress) {
            Attempt::Done(scan) => return Ok(scan),
            Attempt::Cancelled(e) => return Err(e),
            Attempt::Unavailable(reason) if options.strategy == Strategy::Mft => {
                let reason = reason.map_or("MFT scans are Windows-only".into(), |r| r.to_string());
                return Err(io::Error::new(io::ErrorKind::Unsupported, reason));
            }
            Attempt::Unavailable(reason) => reason,
        },
    };
    let engine = Engine {
        method: Method::Walk,
        fallback,
    };
    let mut scan = walker::scan(path, options, |tree, stats| progress(tree, stats, &engine))?;
    scan.engine = engine;
    Ok(scan)
}

#[cfg_attr(not(all(windows, feature = "mft")), allow(dead_code))]
enum Attempt {
    Done(Scan),
    Cancelled(io::Error),
    /// None where no MFT scanner exists for the platform (nothing to explain).
    Unavailable(Option<Fallback>),
}

#[cfg(all(windows, feature = "mft"))]
fn try_mft(
    path: &Path,
    options: &ScanOptions,
    progress: &mut impl FnMut(&Tree, &ScanStats, &Engine),
) -> Attempt {
    use qs_model::{FLAG_SCANNING, ROOT};
    use std::time::Instant;

    let start = Instant::now();
    let volume = match crate::volume::probe(path) {
        Ok(volume) => volume,
        Err(reason) => return Attempt::Unavailable(Some(reason)),
    };
    let engine = Engine {
        method: Method::Mft,
        fallback: None,
    };
    let root_name = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let root_name = root_name.as_os_str().as_encoded_bytes();
    let mut placeholder = Tree::new(root_name);
    placeholder.set_flags(ROOT, FLAG_SCANNING);
    let ntfs_options = qs_ntfs::Options {
        threads: options.threads,
        cancel: options.cancel.clone(),
    };

    let result = qs_ntfs::live::Volume::open(&volume.device).and_then(|device| {
        let geometry = device.geometry()?;
        qs_ntfs::scan(&device, &geometry, root_name, &ntfs_options, |p| {
            let stats = ScanStats {
                files: p.files,
                dirs: p.dirs,
                fraction: Some(p.records as f32 / p.total.max(1) as f32),
                elapsed: start.elapsed(),
                ..ScanStats::default()
            };
            progress(&placeholder, &stats, &engine);
        })
    });
    match result {
        Ok((tree, ntfs)) => Attempt::Done(Scan {
            tree,
            stats: ScanStats {
                files: ntfs.files,
                dirs: ntfs.dirs,
                elapsed: start.elapsed(),
                ..ScanStats::default()
            },
            engine,
        }),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Attempt::Cancelled(e),
        Err(e) => Attempt::Unavailable(Some(Fallback::Failed(e.to_string()))),
    }
}

#[cfg(all(windows, not(feature = "mft")))]
fn try_mft(_: &Path, _: &ScanOptions, _: &mut impl FnMut(&Tree, &ScanStats, &Engine)) -> Attempt {
    Attempt::Unavailable(Some(Fallback::Disabled))
}

#[cfg(not(windows))]
fn try_mft(_: &Path, _: &ScanOptions, _: &mut impl FnMut(&Tree, &ScanStats, &Engine)) -> Attempt {
    Attempt::Unavailable(None)
}
