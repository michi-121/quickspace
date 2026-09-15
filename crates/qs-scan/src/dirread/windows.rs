//! Windows backend: handle-relative opens and bulk listings via ntdll.
//!
//! - Subdirectories are opened with `NtOpenFile` relative to the parent's
//!   handle (the `openat` equivalent), so the kernel never re-parses a full
//!   path and path length limits don't apply.
//! - `NtQueryDirectoryFile(FileIdFullDirectoryInformation)` fills a 64 KiB
//!   buffer with hundreds of entries per call, each carrying logical size,
//!   allocated size, attributes, file ID and (for reparse points) the reparse
//!   tag. No file is ever opened or stat-ed on its own.
//! - Link counts aren't in the listing, so on NTFS every file's ID goes to the
//!   builder, which counts each ID once (as dua does). Other filesystems don't
//!   guarantee unique 64-bit IDs, so there hard links count once per link.
//! - Name-surrogate reparse points (junctions, symlinks, mount points) are
//!   recorded but never followed, and every open passes
//!   `FILE_OPEN_REPARSE_POINT` so a cloud-files provider (OneDrive) is never
//!   asked to hydrate or populate anything: the scan sees what's on disk.
//!
//! Known gap compared to reading the MFT: WOF/CompactOS-compressed files
//! report only their unnamed stream's allocation.

use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use qs_model::Kind;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_ID_FULL_DIR_INFORMATION, FILE_OPEN_FOR_BACKUP_INTENT,
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, FileIdFullDirectoryInformation,
    NtOpenFile, NtQueryDirectoryFile,
};
use windows_sys::Win32::Foundation::{
    HANDLE, NTSTATUS, RtlNtStatusToDosError, STATUS_NO_MORE_FILES, STATUS_NO_SUCH_FILE,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetVolumeInformationByHandleW, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::Listing;

const BUF_WORDS: usize = 64 * 1024 / 8;
/// `IsReparseTagNameSurrogate`: the tag names another file or directory.
const REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// NTFS file reference number, unique within the volume.
pub(crate) type FileKey = u64;

pub(crate) struct Ctx {
    dedupe_by_id: bool,
}

pub(crate) struct Dir(OwnedHandle);

/// An open parent directory plus the UTF-16 names of its subdirectories.
/// Kept alive until the last child has been opened.
struct Parent {
    handle: OwnedHandle,
    names: Box<[u16]>,
}

pub(crate) struct Child {
    parent: Arc<Parent>,
    start: u32,
    end: u32,
}

pub(crate) fn open_root(path: &Path) -> io::Result<(Dir, Ctx)> {
    // The root is opened by path through Win32 (normalization, long paths)
    // and, unlike children, follows a reparse point if the user named one.
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | SYNCHRONIZE)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let ctx = Ctx {
        dedupe_by_id: filesystem_name(&file).is_some_and(|name| name == "NTFS"),
    };
    Ok((Dir(file.into()), ctx))
}

fn filesystem_name(file: &std::fs::File) -> Option<String> {
    let mut name = [0u16; 32];
    // SAFETY: `name` is writable for the length passed; the other outputs are optional.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle() as HANDLE,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    let len = name.iter().position(|&c| c == 0)?;
    (ok != 0).then(|| String::from_utf16_lossy(&name[..len]))
}

pub(crate) fn open(child: Child) -> io::Result<Dir> {
    let name = &child.parent.names[child.start as usize..child.end as usize];
    let name = UNICODE_STRING {
        Length: (name.len() * 2) as u16,
        MaximumLength: (name.len() * 2) as u16,
        Buffer: name.as_ptr().cast_mut(),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: child.parent.handle.as_raw_handle() as HANDLE,
        ObjectName: &name,
        // Case-sensitive: the name is exact, and case-sensitive folders (WSL) may hold "a" and "A".
        Attributes: 0,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut handle: HANDLE = ptr::null_mut();
    let mut iosb = IO_STATUS_BLOCK::default();
    // SAFETY: every pointer refers to a live local for the duration of the call.
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            FILE_LIST_DIRECTORY | SYNCHRONIZE,
            &attrs,
            &mut iosb,
            SHARE_ALL,
            FILE_DIRECTORY_FILE
                | FILE_SYNCHRONOUS_IO_NONALERT
                | FILE_OPEN_FOR_BACKUP_INTENT
                | FILE_OPEN_REPARSE_POINT,
        )
    };
    if status < 0 {
        return Err(nt_error(status));
    }
    // SAFETY: NtOpenFile succeeded, so `handle` is a valid handle we now own.
    Ok(Dir(unsafe { OwnedHandle::from_raw_handle(handle.cast()) }))
}

pub(crate) struct Reader {
    /// u64-backed so records (8-byte aligned) can be read in place.
    buf: Box<[u64]>,
    /// UTF-16 names of this directory's subdirectories, concatenated.
    wide: Vec<u16>,
    /// (entry index, range in `wide`) per subdirectory.
    subdirs: Vec<(u32, u32, u32)>,
    dedupe_by_id: bool,
}

impl Reader {
    pub fn new(ctx: &Ctx) -> Reader {
        Reader {
            buf: vec![0u64; BUF_WORDS].into_boxed_slice(),
            wide: Vec::new(),
            subdirs: Vec::new(),
            dedupe_by_id: ctx.dedupe_by_id,
        }
    }

    /// Appends `dir`'s entries to `out` and one `Child` per subdirectory to
    /// descend into. On error, `out` keeps whatever was listed before it.
    pub fn read(
        &mut self,
        dir: Dir,
        out: &mut Listing,
        subdirs: &mut Vec<(u32, Child)>,
    ) -> io::Result<()> {
        self.wide.clear();
        self.subdirs.clear();
        let result = self.list(&dir, out);
        if !self.subdirs.is_empty() {
            let parent = Arc::new(Parent {
                handle: dir.0,
                names: self.wide.as_slice().into(),
            });
            subdirs.extend(self.subdirs.iter().map(|&(index, start, end)| {
                (
                    index,
                    Child {
                        parent: parent.clone(),
                        start,
                        end,
                    },
                )
            }));
        }
        result
    }

    fn list(&mut self, dir: &Dir, out: &mut Listing) -> io::Result<()> {
        let handle = dir.0.as_raw_handle() as HANDLE;
        loop {
            let mut iosb = IO_STATUS_BLOCK::default();
            // SAFETY: `buf` is writable for its full length and `handle` is a
            // synchronous directory handle, so the call completes before returning.
            let status = unsafe {
                NtQueryDirectoryFile(
                    handle,
                    ptr::null_mut(),
                    None,
                    ptr::null(),
                    &mut iosb,
                    self.buf.as_mut_ptr().cast(),
                    (self.buf.len() * 8) as u32,
                    FileIdFullDirectoryInformation,
                    false,
                    ptr::null(),
                    false,
                )
            };
            match status {
                // NO_SUCH_FILE: an empty directory without "." and ".." (e.g. some volume roots).
                STATUS_NO_MORE_FILES | STATUS_NO_SUCH_FILE => return Ok(()),
                s if s < 0 => return Err(nt_error(s)),
                _ => self.parse(iosb.Information, out),
            }
        }
    }

    fn parse(&mut self, filled: usize, out: &mut Listing) {
        let base = self.buf.as_ptr().cast::<u8>();
        let name_field = std::mem::offset_of!(FILE_ID_FULL_DIR_INFORMATION, FileName);
        let mut offset = 0usize;
        loop {
            debug_assert!(offset + name_field <= filled);
            // SAFETY: the kernel wrote a chain of records into the first
            // `filled` bytes; each starts on an 8-byte boundary and the buffer
            // is fully initialized, so the fixed-size header is readable.
            let record = unsafe { &*base.add(offset).cast::<FILE_ID_FULL_DIR_INFORMATION>() };
            // SAFETY: the name follows the header inside the same record.
            let name = unsafe {
                std::slice::from_raw_parts(
                    base.add(offset + name_field).cast::<u16>(),
                    record.FileNameLength as usize / 2,
                )
            };
            self.push(record, name, out);
            if record.NextEntryOffset == 0 {
                return;
            }
            offset += record.NextEntryOffset as usize;
        }
    }

    #[inline]
    fn push(&mut self, record: &FILE_ID_FULL_DIR_INFORMATION, name: &[u16], out: &mut Listing) {
        const DOT: u16 = b'.' as u16;
        if matches!(name, [DOT] | [DOT, DOT]) {
            return;
        }
        let attrs = record.FileAttributes;
        let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
        // For reparse points, EaSize holds the reparse tag instead.
        let is_link = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0
            && record.EaSize & REPARSE_TAG_NAME_SURROGATE != 0;
        let kind = match (is_link, is_dir) {
            (true, _) => Kind::Link,
            (false, true) => Kind::Dir,
            (false, false) => Kind::File,
        };
        // Folder records carry no meaningful size here (NTFS reports 0), so a
        // folder's total is exactly the sum of its children.
        let (size, alloc) = match is_dir {
            true => (0, 0),
            false => (record.EndOfFile as u64, record.AllocationSize as u64),
        };
        let name_start = out.names.len();
        push_wtf8(name, &mut out.names);
        let index = out.push(name_start, kind, 0, size, alloc);
        let id = record.FileId as u64;
        if kind == Kind::File && self.dedupe_by_id && id != 0 && id != u64::MAX {
            out.links.push((index, id));
        }
        if kind == Kind::Dir {
            let start = self.wide.len() as u32;
            self.wide.extend_from_slice(name);
            self.subdirs.push((index, start, self.wide.len() as u32));
        }
    }
}

fn nt_error(status: NTSTATUS) -> io::Error {
    // SAFETY: pure status-code translation.
    io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32)
}

/// Encodes UTF-16 as WTF-8 (UTF-8 that also allows unpaired surrogates),
/// matching the bytes of `OsStr::as_encoded_bytes` on Windows.
fn push_wtf8(wide: &[u16], out: &mut Vec<u8>) {
    out.reserve(wide.len());
    let mut i = 0;
    while i < wide.len() {
        let unit = wide[i] as u32;
        i += 1;
        if unit < 0x80 {
            out.push(unit as u8);
            continue;
        }
        let c = match (unit, wide.get(i)) {
            (0xD800..0xDC00, Some(&low @ 0xDC00..0xE000)) => {
                i += 1;
                0x10000 + ((unit - 0xD800) << 10 | (low as u32 - 0xDC00))
            }
            _ => unit,
        };
        match c {
            0x80..0x800 => out.extend_from_slice(&[0xC0 | (c >> 6) as u8, 0x80 | (c & 0x3F) as u8]),
            0x800..0x10000 => out.extend_from_slice(&[
                0xE0 | (c >> 12) as u8,
                0x80 | ((c >> 6) & 0x3F) as u8,
                0x80 | (c & 0x3F) as u8,
            ]),
            _ => out.extend_from_slice(&[
                0xF0 | (c >> 18) as u8,
                0x80 | ((c >> 12) & 0x3F) as u8,
                0x80 | ((c >> 6) & 0x3F) as u8,
                0x80 | (c & 0x3F) as u8,
            ]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::push_wtf8;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[test]
    fn wtf8_matches_std() {
        let cases: &[&[u16]] = &[
            &[],
            &[b'a' as u16, b'.' as u16, b'x' as u16],
            &[0xE9, 0x4E2D, 0xFFFF],                     // é, 中, max BMP
            &[0xD83D, 0xDE00],                           // 😀 (surrogate pair)
            &[0xD83D],                                   // lone high surrogate
            &[0xDE00, b'z' as u16],                      // lone low surrogate
            &[0xD83D, 0xD83D, 0xDE00],                   // unpaired high, then a pair
            &[0x7F, 0x80, 0x7FF, 0x800, 0xD7FF, 0xE000], // encoding length boundaries
        ];
        for &wide in cases {
            let mut ours = Vec::new();
            push_wtf8(wide, &mut ours);
            assert_eq!(
                ours,
                OsString::from_wide(wide).as_encoded_bytes(),
                "input {wide:x?}"
            );
        }
    }
}
