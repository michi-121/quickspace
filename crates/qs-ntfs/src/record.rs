//! One MFT record: update-sequence fixups, attribute walking, run lists, and
//! the few facts a size scan keeps per record.
//!
//! Everything here reads raw disk bytes that may be torn (the volume is live)
//! or corrupt, so every field access is bounds-checked and a malformed record
//! is skipped, never trusted.

/// The root folder's record number.
pub(crate) const ROOT_RECORD: u32 = 5;
/// `$BadClus`. Its `$Bad` stream spans the whole volume as one sparse run,
/// and some formatters don't flag it sparse, so its allocation is ignored.
const BADCLUS_RECORD: u32 = 8;

const RECORD_IN_USE: u16 = 0x0001;
/// The record has a `$I30` filename index: it's a folder.
const RECORD_IS_DIRECTORY: u16 = 0x0002;

pub(crate) const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
const ATTR_FILE_NAME: u32 = 0x30;
pub(crate) const ATTR_DATA: u32 = 0x80;
const ATTR_REPARSE_POINT: u32 = 0xC0;
const ATTR_END: u32 = 0xFFFF_FFFF;

const ATTR_COMPRESSION_MASK: u16 = 0x00FF;
const ATTR_SPARSE: u16 = 0x8000;

const NAMESPACE_DOS: u8 = 2;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// `IsReparseTagNameSurrogate`: the tag names another file or folder.
const REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;

/// Update sequence arrays protect every 512 bytes, whatever the sector size.
const FIXUP_BLOCK: usize = 512;

pub(crate) const INFO_DIR: u8 = 1 << 0;
/// A name-surrogate reparse point (junction, symlink, mount point).
pub(crate) const INFO_LINK: u8 = 1 << 1;
/// The unnamed `$DATA` stream's size was found in this record.
pub(crate) const INFO_HAS_SIZE: u8 = 1 << 2;

#[inline]
pub(crate) fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(off..off.checked_add(2)?)?.try_into().ok()?,
    ))
}

#[inline]
pub(crate) fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(off..off.checked_add(4)?)?.try_into().ok()?,
    ))
}

#[inline]
pub(crate) fn u64_at(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        b.get(off..off.checked_add(8)?)?.try_into().ok()?,
    ))
}

/// Splits a file reference into (record number, sequence number).
#[inline]
pub(crate) fn split_ref(reference: u64) -> (u64, u16) {
    (reference & 0xFFFF_FFFF_FFFF, (reference >> 48) as u16)
}

/// Applies the update sequence array in place. False if `rec` isn't a
/// record or was torn mid-write (a block's last two bytes don't match).
pub(crate) fn apply_fixups(rec: &mut [u8]) -> bool {
    if rec.get(..4) != Some(b"FILE") || rec.len() % FIXUP_BLOCK != 0 {
        return false;
    }
    let (Some(usa_off), Some(usa_count)) = (u16_at(rec, 4), u16_at(rec, 6)) else {
        return false;
    };
    let (usa_off, usa_count) = (usa_off as usize, usa_count as usize);
    if usa_count != rec.len() / FIXUP_BLOCK + 1 || usa_off + 2 * usa_count > rec.len() {
        return false;
    }
    let check = [rec[usa_off], rec[usa_off + 1]];
    for i in 1..usa_count {
        let end = i * FIXUP_BLOCK;
        if rec[end - 2..end] != check {
            return false;
        }
        rec[end - 2] = rec[usa_off + 2 * i];
        rec[end - 1] = rec[usa_off + 2 * i + 1];
    }
    true
}

pub(crate) struct Header {
    pub seq: u16,
    pub flags: u16,
    /// File reference of the base record; 0 for a base record. (Extensions
    /// of `$MFT` itself reference record 0 with a non-zero sequence number.)
    pub base_ref: u64,
    attrs: usize,
    end: usize,
}

impl Header {
    pub fn read(rec: &[u8]) -> Option<Header> {
        let attrs = u16_at(rec, 0x14)? as usize;
        let end = (u32_at(rec, 0x18)? as usize).min(rec.len());
        Some(Header {
            seq: u16_at(rec, 0x10)?,
            flags: u16_at(rec, 0x16)?,
            base_ref: u64_at(rec, 0x20)?,
            attrs,
            end,
        })
    }

    pub fn in_use(&self) -> bool {
        self.flags & RECORD_IN_USE != 0
    }
}

/// One attribute of a record, header included.
pub(crate) struct Attr<'a> {
    pub ty: u32,
    raw: &'a [u8],
}

impl<'a> Attr<'a> {
    fn non_resident(&self) -> bool {
        self.raw.get(8).is_some_and(|&b| b != 0)
    }

    fn flags(&self) -> u16 {
        u16_at(self.raw, 0x0C).unwrap_or(0)
    }

    /// The attribute's name as raw UTF-16LE bytes; empty for the unnamed stream.
    pub fn name(&self) -> Option<&'a [u8]> {
        let len = *self.raw.get(9)? as usize * 2;
        let off = u16_at(self.raw, 0x0A)? as usize;
        self.raw.get(off..off + len)
    }

    /// A resident attribute's value.
    pub fn value(&self) -> Option<&'a [u8]> {
        if self.non_resident() {
            return None;
        }
        let len = u32_at(self.raw, 0x10)? as usize;
        let off = u16_at(self.raw, 0x14)? as usize;
        self.raw.get(off..off.checked_add(len)?)
    }

    /// A non-resident attribute's extent header.
    pub fn extent(&self) -> Option<Extent<'a>> {
        if !self.non_resident() || self.raw.len() < 0x40 {
            return None;
        }
        let pairs_off = u16_at(self.raw, 0x20)? as usize;
        let allocated = u64_at(self.raw, 0x28)?;
        // Compressed and sparse attributes carry the clusters actually in
        // use after the other sizes.
        let packed = self.flags() & (ATTR_COMPRESSION_MASK | ATTR_SPARSE) != 0;
        let on_disk = match packed && pairs_off >= 0x48 {
            true => u64_at(self.raw, 0x40)?,
            false => allocated,
        };
        Some(Extent {
            lowest_vcn: u64_at(self.raw, 0x10)?,
            data_size: u64_at(self.raw, 0x30)?,
            initialized_size: u64_at(self.raw, 0x38)?,
            on_disk,
            pairs: self.raw.get(pairs_off..)?,
        })
    }
}

pub(crate) struct Extent<'a> {
    pub lowest_vcn: u64,
    /// Only meaningful on the first extent (`lowest_vcn == 0`), as are the other sizes.
    pub data_size: u64,
    pub initialized_size: u64,
    pub on_disk: u64,
    /// Mapping pairs (the run list), up to the end of the attribute.
    pub pairs: &'a [u8],
}

/// Iterates a record's attributes; stops at the end marker or at the first
/// malformed attribute.
pub(crate) fn attributes<'a>(rec: &'a [u8], header: &Header) -> impl Iterator<Item = Attr<'a>> {
    let mut off = header.attrs;
    let end = header.end;
    std::iter::from_fn(move || {
        let ty = u32_at(rec, off)?;
        let len = u32_at(rec, off + 4)? as usize;
        if ty == ATTR_END || len < 0x10 || off + len > end {
            return None;
        }
        let raw = &rec[off..off + len];
        off += len;
        Some(Attr { ty, raw })
    })
}

/// A cluster run: `clusters` clusters of the stream starting at `vcn` live
/// at `lcn`, or nowhere (`None`, a sparse hole).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub vcn: u64,
    pub clusters: u64,
    pub lcn: Option<u64>,
}

/// Decodes a mapping pairs array whose first run starts at `vcn`. None if malformed.
pub(crate) fn decode_runs(mut pairs: &[u8], mut vcn: u64, out: &mut Vec<Run>) -> Option<()> {
    let mut lcn = 0i64;
    loop {
        let header = *pairs.first()?;
        if header == 0 {
            return Some(());
        }
        let len_size = (header & 0x0F) as usize;
        let off_size = (header >> 4) as usize;
        if len_size == 0 || len_size > 8 || off_size > 8 || pairs.len() < 1 + len_size + off_size {
            return None;
        }
        let field = |bytes: &[u8]| {
            let mut buf = [0u8; 8];
            buf[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(buf)
        };
        let clusters = field(&pairs[1..1 + len_size]);
        let run_lcn = match off_size {
            0 => None,
            n => {
                // Sign-extend the delta from its stored width.
                let shift = 64 - 8 * n as u32;
                let delta =
                    ((field(&pairs[1 + len_size..1 + len_size + n]) << shift) as i64) >> shift;
                lcn = lcn.checked_add(delta).filter(|&l| l >= 0)?;
                Some(lcn as u64)
            }
        };
        if clusters == 0 {
            return None;
        }
        out.push(Run {
            vcn,
            clusters,
            lcn: run_lcn,
        });
        vcn = vcn.checked_add(clusters)?;
        pairs = &pairs[1 + len_size + off_size..];
    }
}

/// What the tree needs from one record.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RecordInfo {
    pub number: u32,
    /// The base record this one extends; `number` for a base record.
    pub base: u32,
    /// A base record's own sequence number; for an extension, the base's
    /// expected one.
    pub seq: u16,
    /// `INFO_*` bits.
    pub flags: u8,
    /// Logical size of the unnamed `$DATA` stream.
    pub size: u64,
    /// Bytes allocated to every `$DATA` stream in this record, named ones included.
    pub alloc: u64,
    /// This record's names are `Parsed::names[names_start..names_end]`.
    pub names_start: u32,
    pub names_end: u32,
}

/// One hard link: a name in a parent folder.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NameInfo {
    /// `u32::MAX` if the parent's record number doesn't fit (never valid).
    pub parent: u32,
    pub parent_seq: u16,
    pub len: u16,
    /// WTF-8 bytes at `Parsed::name_bytes[off..off + len]`.
    pub off: u32,
}

/// Records parsed from one chunk of the MFT.
#[derive(Default)]
pub(crate) struct Parsed {
    pub records: Vec<RecordInfo>,
    pub names: Vec<NameInfo>,
    pub name_bytes: Vec<u8>,
    /// Records in use whose fixups failed: torn or corrupt.
    pub bad: u64,
    pub files: u64,
    pub dirs: u64,
}

impl Parsed {
    /// Parses record `number`, fixing it up in place. Unused records are ignored.
    pub fn record(&mut self, number: u32, rec: &mut [u8]) {
        let Some(header) = Header::read(rec) else {
            return;
        };
        if rec.get(..4) != Some(b"FILE") || !header.in_use() {
            // Never used (zeroed), or deleted.
            self.bad += (rec.get(..4) == Some(b"BAAD")) as u64;
            return;
        }
        if !apply_fixups(rec) {
            self.bad += 1;
            return;
        }
        let is_base = header.base_ref == 0;
        let (base, base_seq) = split_ref(header.base_ref);
        let Ok(base) = u32::try_from(if is_base { number as u64 } else { base }) else {
            return;
        };
        let mut info = RecordInfo {
            number,
            base,
            seq: if is_base { header.seq } else { base_seq },
            flags: 0,
            names_start: self.names.len() as u32,
            ..RecordInfo::default()
        };
        if header.flags & RECORD_IS_DIRECTORY != 0 {
            info.flags |= INFO_DIR;
        }
        let mut reparse_tag = None;
        let mut reparse_elsewhere = false;
        let mut name_tag = 0;
        let rec = &*rec;
        for attr in attributes(rec, &header) {
            match attr.ty {
                ATTR_DATA => {
                    let unnamed = attr.name().is_some_and(|n| n.is_empty());
                    if let Some(value) = attr.value() {
                        // Resident data lives inside the record: nothing allocated.
                        if unnamed {
                            info.size = value.len() as u64;
                            info.flags |= INFO_HAS_SIZE;
                        }
                    } else if let Some(extent) = attr.extent() {
                        if extent.lowest_vcn != 0 {
                            continue;
                        }
                        if number != BADCLUS_RECORD || unnamed {
                            info.alloc = info.alloc.saturating_add(extent.on_disk);
                        }
                        if unnamed {
                            info.size = extent.data_size;
                            info.flags |= INFO_HAS_SIZE;
                        }
                    }
                }
                ATTR_FILE_NAME => {
                    if let Some(tag) = self.file_name(attr.value()) {
                        name_tag = tag;
                    }
                }
                ATTR_REPARSE_POINT => match attr.value() {
                    Some(value) => reparse_tag = u32_at(value, 0),
                    None => reparse_elsewhere = true,
                },
                _ => {}
            }
        }
        // A non-resident reparse point's tag is only duplicated in its names.
        if reparse_elsewhere && reparse_tag.is_none() {
            reparse_tag = Some(name_tag);
        }
        if reparse_tag.is_some_and(|tag| tag & REPARSE_TAG_NAME_SURROGATE != 0) {
            info.flags |= INFO_LINK;
        }
        info.names_end = self.names.len() as u32;
        if is_base {
            match info.flags & INFO_DIR {
                0 => self.files += 1,
                _ => self.dirs += 1,
            }
        }
        self.records.push(info);
    }

    /// Records a `$FILE_NAME` value unless it's a DOS 8.3 alias. Returns the
    /// reparse tag it duplicates, if any.
    fn file_name(&mut self, value: Option<&[u8]>) -> Option<u32> {
        let value = value?;
        let (parent, parent_seq) = split_ref(u64_at(value, 0)?);
        let attributes = u32_at(value, 0x38)?;
        let tag = u32_at(value, 0x3C)?;
        let len = *value.get(0x40)? as usize;
        let namespace = *value.get(0x41)?;
        let name = value.get(0x42..0x42 + 2 * len)?;
        if namespace != NAMESPACE_DOS {
            let off = self.name_bytes.len();
            qs_model::push_wtf8(
                name.chunks_exact(2)
                    .map(|u| u16::from_le_bytes([u[0], u[1]])),
                &mut self.name_bytes,
            );
            self.names.push(NameInfo {
                parent: u32::try_from(parent).unwrap_or(u32::MAX),
                parent_seq,
                len: (self.name_bytes.len() - off) as u16,
                off: off as u32,
            });
        }
        (attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0).then_some(tag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_decode_relative_and_sparse() {
        // 0x21: 1-byte length, 2-byte offset. 0x01: sparse run of 4.
        // 0x11 with offset 0xF0 (-16): back 16 clusters.
        let pairs = [0x21, 0x10, 0x00, 0x01, 0x01, 0x04, 0x11, 0x08, 0xF0, 0x00];
        let mut runs = Vec::new();
        decode_runs(&pairs, 0, &mut runs).unwrap();
        assert_eq!(
            runs,
            [
                Run {
                    vcn: 0,
                    clusters: 16,
                    lcn: Some(256)
                },
                Run {
                    vcn: 16,
                    clusters: 4,
                    lcn: None
                },
                Run {
                    vcn: 20,
                    clusters: 8,
                    lcn: Some(240)
                },
            ]
        );
    }

    #[test]
    fn malformed_runs_are_rejected() {
        let mut runs = Vec::new();
        assert!(
            decode_runs(&[0x21, 0x10], 0, &mut runs).is_none(),
            "truncated"
        );
        assert!(
            decode_runs(&[0x11, 0x01, 0x80, 0x00], 0, &mut runs).is_none(),
            "negative LCN"
        );
        assert!(
            decode_runs(&[0x11, 0x01, 0x05], 0, &mut runs).is_none(),
            "no terminator"
        );
        assert!(
            decode_runs(&[0x90, 0x01, 0x05, 0x00], 0, &mut runs).is_none(),
            "9-byte field"
        );
    }

    #[test]
    fn fixups_restore_block_ends_and_catch_torn_records() {
        let mut rec = vec![0u8; 1024];
        rec[..4].copy_from_slice(b"FILE");
        rec[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        rec[6..8].copy_from_slice(&3u16.to_le_bytes());
        rec[0x30..0x36].copy_from_slice(&[0xAB, 0xCD, 0x11, 0x22, 0x33, 0x44]);
        rec[510..512].copy_from_slice(&[0xAB, 0xCD]);
        rec[1022..1024].copy_from_slice(&[0xAB, 0xCD]);
        let mut torn = rec.clone();
        torn[1022] = 0;

        assert!(apply_fixups(&mut rec));
        assert_eq!(rec[510..512], [0x11, 0x22]);
        assert_eq!(rec[1022..1024], [0x33, 0x44]);
        assert!(!apply_fixups(&mut torn));
    }
}
