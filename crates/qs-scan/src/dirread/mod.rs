//! Per-OS directory listing. Every backend exposes the same items:
//!
//! - `Ctx`: facts about the scan root that readers need (e.g. its device).
//! - `Dir`: an open directory.
//! - `Child`: what a job needs to open a subdirectory later, on any thread.
//! - `open_root(&Path) -> io::Result<(Dir, Ctx)>` and `open(Child) -> io::Result<Dir>`.
//! - `Reader`: per-thread scratch state; `Reader::read` lists one `Dir`.
//!
//! The only per-file cost should be whatever the OS makes unavoidable: on
//! Windows none (sizes come back with the listing); on Unix, one `fstatat`.

use qs_model::{Kind, NewEntry};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

#[cfg(unix)]
mod portable;
#[cfg(unix)]
pub(crate) use portable::*;

#[cfg(not(any(windows, unix)))]
compile_error!("qs-scan supports Windows and Unix only");

/// One directory's entries, as sent from a worker to the tree builder.
#[derive(Default)]
pub(crate) struct Listing {
    pub entries: Vec<NewEntry>,
    pub names: Vec<u8>,
    /// Files that may have other hard links, as (entry index, identity).
    /// The builder counts each identity once.
    pub links: Vec<(u32, FileKey)>,
}

impl Listing {
    /// Records an entry whose name was just appended to `names` starting at `name_start`.
    #[inline]
    pub fn push(&mut self, name_start: usize, kind: Kind, flags: u8, size: u64, alloc: u64) -> u32 {
        // Components are at most 255 UTF-16 units (765 WTF-8 bytes) on every
        // supported filesystem; clamp rather than corrupt the pool if not.
        let len = (self.names.len() - name_start).min(u16::MAX as usize);
        self.names.truncate(name_start + len);
        let index = self.entries.len() as u32;
        self.entries.push(NewEntry {
            name_off: name_start as u32,
            name_len: len as u16,
            kind,
            flags,
            size,
            alloc,
        });
        index
    }

    /// Moves the contents out as a right-sized copy, keeping this buffer's capacity for the next directory.
    pub fn take_exact(&mut self) -> Listing {
        let out = Listing {
            entries: self.entries.as_slice().into(),
            names: self.names.as_slice().into(),
            links: self.links.as_slice().into(),
        };
        self.entries.clear();
        self.names.clear();
        self.links.clear();
        out
    }
}
