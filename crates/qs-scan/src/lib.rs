//! Filesystem scanners that produce a [`qs_model::Tree`].
//!
//! Only the cross-platform parallel walker exists so far. The NTFS MFT
//! scanner (docs/architecture.md §2) will sit beside it behind a flag.

mod dirread;
pub mod walker;

pub use walker::{Scan, ScanOptions, ScanStats, default_threads, scan};
