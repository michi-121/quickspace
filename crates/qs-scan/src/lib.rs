//! Filesystem scanners that produce a [`qs_model::Tree`].
//!
//! [`scan`] picks one ([`select`]): on Windows it reads the NTFS Master File
//! Table (`qs-ntfs`) when the target is a whole NTFS volume and the process
//! is elevated; everywhere else, and whenever that isn't possible or fails,
//! it runs the parallel directory [`walker`].

mod dirread;
pub mod select;
mod volume;
pub mod walker;

pub use select::{Engine, Fallback, Method, Strategy, scan};
pub use walker::{Scan, ScanOptions, ScanStats, default_threads};
