//! Unix backend built on `std::fs`. The baseline for Linux and macOS until
//! the `getdents64`+`statx` (Linux) and `getattrlistbulk` (macOS) readers
//! from the architecture doc land.
//!
//! Costs per entry: `DirEntry::metadata` is one `fstatat` relative to the
//! directory's fd on Linux (a full-path `lstat` on macOS). Symlinks are never
//! followed, other filesystems are recorded but not entered, and files with
//! several hard links are identified so the builder counts them once.

use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use qs_model::{FLAG_OTHER_FS, Kind};

use super::Listing;

/// (device, inode).
pub(crate) type FileKey = (u64, u64);

pub(crate) struct Ctx {
    root_dev: u64,
}

pub(crate) struct Dir {
    path: PathBuf,
    entries: fs::ReadDir,
}

pub(crate) type Child = PathBuf;

pub(crate) fn open_root(path: &Path) -> io::Result<(Dir, Ctx)> {
    let root_dev = fs::metadata(path)?.dev();
    Ok((open(path.to_path_buf())?, Ctx { root_dev }))
}

pub(crate) fn open(path: Child) -> io::Result<Dir> {
    let entries = fs::read_dir(&path)?;
    Ok(Dir { path, entries })
}

pub(crate) struct Reader {
    root_dev: u64,
}

impl Reader {
    pub fn new(ctx: &Ctx) -> Reader {
        Reader {
            root_dev: ctx.root_dev,
        }
    }

    /// Appends `dir`'s entries to `out` and one `Child` per subdirectory to
    /// descend into. Entries that can't be stat-ed are kept with size 0 and the
    /// first such error is returned after the listing completes.
    pub fn read(
        &mut self,
        dir: Dir,
        out: &mut Listing,
        subdirs: &mut Vec<(u32, Child)>,
    ) -> io::Result<()> {
        let mut first_error = None;
        for entry in dir.entries {
            let entry = entry?;
            let name = entry.file_name();
            let name_start = out.names.len();
            out.names.extend_from_slice(name.as_bytes());
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    out.names.truncate(name_start); // deleted since listing
                    continue;
                }
                Err(e) => {
                    let kind = match entry.file_type() {
                        Ok(t) if t.is_dir() => Kind::Dir,
                        Ok(t) if t.is_symlink() => Kind::Link,
                        _ => Kind::File,
                    };
                    out.push(name_start, kind, 0, 0, 0);
                    first_error.get_or_insert(e);
                    continue;
                }
            };
            let file_type = meta.file_type();
            let kind = if file_type.is_dir() {
                Kind::Dir
            } else if file_type.is_file() {
                Kind::File
            } else if file_type.is_symlink() {
                Kind::Link
            } else {
                Kind::Other
            };
            let other_fs = kind == Kind::Dir && meta.dev() != self.root_dev;
            let flags = if other_fs { FLAG_OTHER_FS } else { 0 };
            let index = out.push(name_start, kind, flags, meta.len(), meta.blocks() * 512);
            if kind == Kind::File && meta.nlink() > 1 {
                out.links.push((index, (meta.dev(), meta.ino())));
            }
            if kind == Kind::Dir && !other_fs {
                subdirs.push((index, dir.path.join(&name)));
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}
