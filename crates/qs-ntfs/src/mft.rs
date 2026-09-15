//! Where the MFT is: volume geometry, and the cluster runs of `$MFT` itself.

use std::io;

use crate::io::ReadAt;
use crate::record::{
    ATTR_ATTRIBUTE_LIST, ATTR_DATA, Attr, Header, Run, apply_fixups, attributes, decode_runs,
    split_ref, u16_at, u32_at, u64_at,
};

/// A fragmented `$MFT` or attribute list is at most this big; anything
/// larger is corruption.
const MAX_ATTRIBUTE_LIST: u64 = 16 << 20;

pub(crate) fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_owned())
}

/// The layout facts needed to find and split the MFT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub cluster_size: u64,
    /// Size of one MFT record (a "file record segment"), usually 1 KiB.
    pub record_size: u64,
    /// First cluster of the MFT.
    pub mft_lcn: u64,
}

impl Geometry {
    /// Reads the geometry from an NTFS boot sector (the first sector of the volume).
    pub fn from_boot_sector(boot: &[u8]) -> io::Result<Geometry> {
        if boot.get(3..11) != Some(&b"NTFS    "[..]) {
            return Err(invalid("not an NTFS volume"));
        }
        let field = |off| {
            boot.get(off)
                .copied()
                .ok_or_else(|| invalid("boot sector too short"))
        };
        let sector = u16_at(boot, 0x0B).ok_or_else(|| invalid("boot sector too short"))? as u64;
        // Above 0x80, sectors per cluster is stored as a negative power of two.
        let per_cluster = match field(0x0D)? {
            n @ 0..=0x80 => n as u64,
            n => 1u64.checked_shl(256 - n as u32).unwrap_or(0),
        };
        let cluster_size = sector * per_cluster;
        // Clusters per record, or if negative, a power of two in bytes.
        let record_size = match field(0x40)? as i8 {
            n @ 0.. => n as u64 * cluster_size,
            n => 1u64.checked_shl(-(n as i32) as u32).unwrap_or(0),
        };
        let mft_lcn = u64_at(boot, 0x30).ok_or_else(|| invalid("boot sector too short"))?;
        Geometry {
            cluster_size,
            record_size,
            mft_lcn,
        }
        .validated()
    }

    pub(crate) fn validated(self) -> io::Result<Geometry> {
        let pow2_in = |n: u64, lo: u64, hi: u64| n.is_power_of_two() && (lo..=hi).contains(&n);
        if !pow2_in(self.cluster_size, 512, 1 << 28) || !pow2_in(self.record_size, 512, 1 << 16) {
            return Err(invalid("unsupported NTFS cluster or record size"));
        }
        Ok(self)
    }
}

/// The MFT as a stream: its runs and how many records it holds.
pub(crate) struct Mft {
    runs: Vec<Run>,
    cluster: u64,
    pub records: u64,
}

impl Mft {
    /// Reads record 0 (`$MFT`'s own record) and decodes where the rest lives,
    /// following its attribute list if the MFT is fragmented enough to need one.
    pub fn locate<R: ReadAt + ?Sized>(volume: &R, geometry: &Geometry) -> io::Result<Mft> {
        let record_size = geometry.record_size as usize;
        let mut mft = Mft {
            runs: Vec::new(),
            cluster: geometry.cluster_size,
            records: 0,
        };
        let start = geometry
            .mft_lcn
            .checked_mul(geometry.cluster_size)
            .ok_or_else(|| invalid("MFT location out of range"))?;
        let mut rec = vec![0u8; record_size];
        volume.read_exact_at(&mut rec, start)?;
        if !apply_fixups(&mut rec) {
            return Err(invalid("the MFT's first record is damaged"));
        }
        let header =
            Header::read(&rec).ok_or_else(|| invalid("the MFT's first record is damaged"))?;

        let mut valid_bytes = None;
        let mut list = None;
        for attr in attributes(&rec, &header) {
            match attr.ty {
                ATTR_DATA if attr.name().is_some_and(|n| n.is_empty()) => {
                    let first = mft.add_extent(&attr)?;
                    valid_bytes = valid_bytes.or(first);
                }
                ATTR_ATTRIBUTE_LIST => {
                    list = Some(match attr.value() {
                        Some(value) => value.to_vec(),
                        None => mft.read_attribute(volume, &attr)?,
                    });
                }
                _ => {}
            }
        }

        // Extents in extension records. The list is sorted by type, then VCN,
        // so each extension record lies in the extents found before it.
        let list = list.unwrap_or_default();
        let mut seen = Vec::new();
        let mut off = 0;
        // Entry: type, entry length, name length, name offset, first VCN, record.
        while let (Some(ty), Some(len), Some(reference)) = (
            u32_at(&list, off),
            u16_at(&list, off + 4),
            u64_at(&list, off + 0x10),
        ) {
            let name_len = list[off + 6];
            if len < 0x1A {
                break;
            }
            off += len as usize;
            let (record, _) = split_ref(reference);
            if ty != ATTR_DATA || name_len != 0 || record == 0 || seen.contains(&record) {
                continue;
            }
            seen.push(record);
            mft.runs.sort_unstable_by_key(|r| r.vcn);
            let mut ext = vec![0u8; record_size];
            let pos = record
                .checked_mul(geometry.record_size)
                .ok_or_else(|| invalid("MFT extension record out of range"))?;
            mft.read(volume, pos, &mut ext)?;
            let ext_header = match apply_fixups(&mut ext) {
                true => Header::read(&ext),
                false => None,
            };
            let ext_header = ext_header
                .filter(|h| h.in_use() && h.base_ref != 0 && split_ref(h.base_ref).0 == 0)
                .ok_or_else(|| invalid("an MFT extension record is damaged"))?;
            for attr in attributes(&ext, &ext_header) {
                if attr.ty == ATTR_DATA && attr.name().is_some_and(|n| n.is_empty()) {
                    let first = mft.add_extent(&attr)?;
                    valid_bytes = valid_bytes.or(first);
                }
            }
        }

        mft.runs.sort_unstable_by_key(|r| r.vcn);
        let mut next_vcn = 0;
        for run in &mft.runs {
            if run.vcn != next_vcn {
                return Err(invalid("the MFT's cluster runs have a gap"));
            }
            next_vcn = run.vcn + run.clusters;
        }
        let valid_bytes = valid_bytes.ok_or_else(|| invalid("the MFT has no data"))?;
        let mapped = next_vcn.saturating_mul(mft.cluster);
        mft.records = valid_bytes.min(mapped) / geometry.record_size;
        Ok(mft)
    }

    /// Adds a non-resident `$DATA` extent's runs. Returns the stream's valid
    /// length if this is its first extent.
    fn add_extent(&mut self, attr: &Attr) -> io::Result<Option<u64>> {
        let extent = attr
            .extent()
            .ok_or_else(|| invalid("the MFT's data is malformed"))?;
        decode_runs(extent.pairs, extent.lowest_vcn, &mut self.runs)
            .ok_or_else(|| invalid("the MFT's cluster runs are malformed"))?;
        Ok((extent.lowest_vcn == 0).then(|| extent.initialized_size.min(extent.data_size)))
    }

    /// Reads a non-resident attribute of record 0 (its attribute list).
    fn read_attribute<R: ReadAt + ?Sized>(&self, volume: &R, attr: &Attr) -> io::Result<Vec<u8>> {
        let malformed = || invalid("the MFT's attribute list is malformed");
        let extent = attr
            .extent()
            .filter(|e| e.lowest_vcn == 0)
            .ok_or_else(malformed)?;
        if extent.data_size > MAX_ATTRIBUTE_LIST {
            return Err(malformed());
        }
        let mut runs = Vec::new();
        decode_runs(extent.pairs, 0, &mut runs).ok_or_else(malformed)?;
        let mut out = vec![0u8; extent.data_size as usize];
        read_runs(volume, &runs, self.cluster, 0, &mut out)?;
        Ok(out)
    }

    /// Reads `buf.len()` bytes of the MFT stream from byte `pos`.
    pub fn read<R: ReadAt + ?Sized>(&self, volume: &R, pos: u64, buf: &mut [u8]) -> io::Result<()> {
        read_runs(volume, &self.runs, self.cluster, pos, buf)
    }
}

/// Reads a stream described by `runs` (sorted by VCN); holes read as zeros.
fn read_runs<R: ReadAt + ?Sized>(
    volume: &R,
    runs: &[Run],
    cluster: u64,
    mut pos: u64,
    mut buf: &mut [u8],
) -> io::Result<()> {
    let out_of_range = || invalid("MFT read outside its cluster runs");
    while !buf.is_empty() {
        let vcn = pos / cluster;
        let i = runs.partition_point(|r| r.vcn + r.clusters <= vcn);
        let run = runs
            .get(i)
            .filter(|r| r.vcn <= vcn)
            .ok_or_else(out_of_range)?;
        let run_start = run.vcn * cluster;
        let run_end = (run.vcn + run.clusters)
            .checked_mul(cluster)
            .ok_or_else(out_of_range)?;
        let n = (run_end - pos).min(buf.len() as u64) as usize;
        let (now, rest) = std::mem::take(&mut buf).split_at_mut(n);
        match run.lcn {
            None => now.fill(0),
            Some(lcn) => {
                let at = lcn
                    .checked_mul(cluster)
                    .and_then(|b| b.checked_add(pos - run_start))
                    .ok_or_else(out_of_range)?;
                volume.read_exact_at(now, at)?;
            }
        }
        pos += n as u64;
        buf = rest;
    }
    Ok(())
}
