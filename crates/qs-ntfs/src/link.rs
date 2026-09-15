//! Turns parsed records into a [`Tree`].
//!
//! Chunks arrive in any order, so [`Table::merge`] only files each record's
//! facts under its record number. Extension records are kept aside and
//! applied once every base record is known ([`Table::apply_extensions`]),
//! because their sequence number has to be checked against the base's.
//! [`Table::build`] then groups names by parent with a counting sort and
//! attaches folders breadth first from the root, which gives exactly the
//! order [`Tree::attach_children`] wants: each folder's children in one
//! contiguous range, numbered after the folder.

use std::collections::VecDeque;
use std::io;

use qs_model::{FLAG_HARDLINK_DUP, Kind, NewEntry, NodeId, ROOT, Tree};

use crate::mft::invalid;
use crate::record::{
    INFO_DIR, INFO_HAS_SIZE, INFO_LINK, NameInfo, Parsed, ROOT_RECORD, RecordInfo,
};

const REC_IN_USE: u8 = 1 << 5;
/// The record's size was given to one of its names; the others are duplicates.
const REC_COUNTED: u8 = 1 << 6;
/// The folder's children were attached (guards against corrupt folder cycles).
const REC_EXPANDED: u8 = 1 << 7;

#[derive(Clone, Copy, Default)]
struct Rec {
    size: u64,
    alloc: u64,
    seq: u16,
    /// `INFO_*` and `REC_*` bits.
    flags: u8,
}

#[derive(Clone, Copy)]
struct Name {
    record: u32,
    parent: u32,
    off: u32,
    len: u16,
    parent_seq: u16,
}

struct Extension {
    info: RecordInfo,
    /// Offsets are into `name_bytes`.
    names: Vec<NameInfo>,
    name_bytes: Vec<u8>,
}

pub(crate) struct Table {
    recs: Vec<Rec>,
    names: Vec<Name>,
    pool: Vec<u8>,
    extensions: Vec<Extension>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Entries in the tree that aren't folders (each hard link counts).
    pub files: u64,
    pub dirs: u64,
    /// Records the MFT holds, in use or not.
    pub records: u64,
    /// In-use records that failed their consistency check (torn or corrupt).
    pub bad_records: u64,
    /// Names whose parent folder no longer exists; not in the tree.
    pub orphans: u64,
}

impl Table {
    pub fn new(records: usize) -> Table {
        Table {
            recs: vec![Rec::default(); records],
            names: Vec::new(),
            pool: Vec::new(),
            extensions: Vec::new(),
        }
    }

    pub fn merge(&mut self, parsed: &Parsed) -> io::Result<()> {
        let base = u32::try_from(self.pool.len())
            .ok()
            .filter(|b| b.checked_add(parsed.name_bytes.len() as u32).is_some())
            .ok_or_else(|| invalid("names exceed 4 GiB"))?;
        self.pool.extend_from_slice(&parsed.name_bytes);
        for info in &parsed.records {
            let names = &parsed.names[info.names_start as usize..info.names_end as usize];
            if info.base != info.number {
                let mut ext = Extension {
                    info: *info,
                    names: Vec::with_capacity(names.len()),
                    name_bytes: Vec::new(),
                };
                for n in names {
                    let bytes = &parsed.name_bytes[n.off as usize..n.off as usize + n.len as usize];
                    ext.names.push(NameInfo {
                        off: ext.name_bytes.len() as u32,
                        ..*n
                    });
                    ext.name_bytes.extend_from_slice(bytes);
                }
                self.extensions.push(ext);
                continue;
            }
            let Some(rec) = self.recs.get_mut(info.number as usize) else {
                continue;
            };
            *rec = Rec {
                size: info.size,
                alloc: info.alloc,
                seq: info.seq,
                flags: info.flags | REC_IN_USE,
            };
            self.names.extend(names.iter().map(|n| Name {
                record: info.number,
                parent: n.parent,
                off: base + n.off,
                len: n.len,
                parent_seq: n.parent_seq,
            }));
        }
        Ok(())
    }

    /// Folds extension records into their base records. Stale extensions
    /// (base gone or reused) are dropped.
    pub fn apply_extensions(&mut self) -> io::Result<()> {
        for ext in std::mem::take(&mut self.extensions) {
            let info = ext.info;
            let Some(rec) = self.recs.get_mut(info.base as usize) else {
                continue;
            };
            if rec.flags & REC_IN_USE == 0 || rec.seq != info.seq {
                continue;
            }
            rec.alloc = rec.alloc.saturating_add(info.alloc);
            if info.flags & INFO_HAS_SIZE != 0 {
                rec.size = info.size;
            }
            rec.flags |= info.flags & (INFO_HAS_SIZE | INFO_LINK);
            for n in &ext.names {
                let bytes = &ext.name_bytes[n.off as usize..n.off as usize + n.len as usize];
                let off =
                    u32::try_from(self.pool.len()).map_err(|_| invalid("names exceed 4 GiB"))?;
                self.pool.extend_from_slice(bytes);
                self.names.push(Name {
                    record: info.base,
                    parent: n.parent,
                    off,
                    len: n.len,
                    parent_seq: n.parent_seq,
                });
            }
        }
        Ok(())
    }

    pub fn build(mut self, root_name: &[u8], stats: &mut Stats) -> io::Result<Tree> {
        let count = self.recs.len();
        if self.names.len() > u32::MAX as usize {
            return Err(invalid("the volume has more than 4 billion names"));
        }
        let root = self
            .recs
            .get(ROOT_RECORD as usize)
            .copied()
            .unwrap_or_default();
        if root.flags & (REC_IN_USE | INFO_DIR) != REC_IN_USE | INFO_DIR {
            return Err(invalid("the MFT has no root folder"));
        }

        // A name is placed if its parent is an in-use folder with the
        // sequence number the name expects (0 means unchecked).
        let recs = &self.recs;
        let placed = |n: &Name| {
            let parent = recs.get(n.parent as usize).copied().unwrap_or_default();
            n.record != n.parent
                && parent.flags & (REC_IN_USE | INFO_DIR) == REC_IN_USE | INFO_DIR
                && (n.parent_seq == 0 || n.parent_seq == parent.seq)
        };
        // Counting sort of names by parent: children of record r are
        // `order[start[r]..start[r + 1]]`.
        let mut start = vec![0u32; count + 1];
        for n in self.names.iter().filter(|n| placed(n)) {
            start[n.parent as usize + 1] += 1;
        }
        for r in 0..count {
            start[r + 1] += start[r];
        }
        let placed_count = start[count] as usize;
        // The root lists itself as its own parent; that name isn't an orphan.
        let self_names = self.names.iter().filter(|n| n.record == n.parent).count();
        stats.orphans = (self.names.len() - placed_count - self_names) as u64;
        let mut order = vec![0u32; placed_count];
        let mut cursor = start[..count].to_vec();
        for (i, n) in self.names.iter().enumerate().filter(|(_, n)| placed(n)) {
            let slot = &mut cursor[n.parent as usize];
            order[*slot as usize] = i as u32;
            *slot += 1;
        }
        drop(cursor);

        let mut tree = Tree::new(root_name);
        let mut next_id = ROOT as u64 + 1;
        let mut queue = VecDeque::from([(ROOT_RECORD, ROOT)]);
        self.recs[ROOT_RECORD as usize].flags |= REC_EXPANDED;
        let mut entries = Vec::new();
        let mut names = Vec::new();
        while let Some((record, node)) = queue.pop_front() {
            let children =
                &order[start[record as usize] as usize..start[record as usize + 1] as usize];
            if children.is_empty() {
                continue;
            }
            entries.clear();
            names.clear();
            for &i in children {
                let n = self.names[i as usize];
                let rec = &mut self.recs[n.record as usize];
                let kind = match (rec.flags & INFO_LINK != 0, rec.flags & INFO_DIR != 0) {
                    (true, _) => Kind::Link,
                    (false, true) => Kind::Dir,
                    (false, false) => Kind::File,
                };
                // As in the walker, a folder's own size is 0 and its total is its contents.
                let (mut size, mut alloc, mut flags) = match rec.flags & INFO_DIR {
                    0 => (rec.size, rec.alloc, 0),
                    _ => (0, 0, 0),
                };
                if rec.flags & REC_COUNTED != 0 {
                    (size, alloc, flags) = (0, 0, FLAG_HARDLINK_DUP);
                } else if rec.flags & INFO_DIR == 0 {
                    rec.flags |= REC_COUNTED;
                }
                let name_start = names.len();
                names
                    .extend_from_slice(&self.pool[n.off as usize..n.off as usize + n.len as usize]);
                entries.push(NewEntry {
                    name_off: name_start as u32,
                    name_len: n.len,
                    kind,
                    flags,
                    size,
                    alloc,
                });
                match kind {
                    Kind::Dir => stats.dirs += 1,
                    _ => stats.files += 1,
                }
            }
            if next_id + children.len() as u64 > u32::MAX as u64 {
                return Err(invalid("the volume has more than 4 billion entries"));
            }
            let first = next_id as NodeId;
            next_id += children.len() as u64;
            tree.attach_children(node, first, &entries, &names);
            for (k, &i) in children.iter().enumerate() {
                let record = self.names[i as usize].record;
                let rec = &mut self.recs[record as usize];
                if entries[k].kind == Kind::Dir && rec.flags & REC_EXPANDED == 0 {
                    rec.flags |= REC_EXPANDED;
                    queue.push_back((record, first + k as NodeId));
                }
            }
        }
        tree.shrink_to_fit();
        Ok(tree)
    }
}
