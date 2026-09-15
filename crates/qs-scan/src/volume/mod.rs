//! What volume a scan target is on, and whether this process may read it raw.
//! Only Windows needs this so far: it decides between the MFT and the walker.

#[cfg(all(windows, feature = "mft"))]
mod windows;
#[cfg(all(windows, feature = "mft"))]
pub(crate) use windows::*;
