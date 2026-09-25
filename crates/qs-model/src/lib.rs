//! In-memory file tree shared by every QuickSpace scanner.
//!
//! The tree is a flat arena of fixed-size (40-byte) [`Node`]s addressed by
//! `u32` index, plus one string pool holding every name. Scanners fill it
//! through [`Tree::attach_children`], which keeps these invariants:
//!
//! - index 0 ([`ROOT`]) is the scanned folder;
//! - a folder's children occupy one contiguous index range
//!   `first_child..first_child + child_count`;
//! - every child has a larger index than its parent;
//! - a folder's `size`, `alloc` and `items` always equal the sum over the
//!   children attached so far (plus its own size, which is 0 on NTFS), so
//!   totals are correct at any moment during a scan, not just at the end;
//! - while a scan runs, [`FLAG_SCANNING`] marks the folders whose totals may
//!   still grow, and a folder without it has no descendant with it.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Range;

pub mod filetype;

pub type NodeId = u32;

pub const ROOT: NodeId = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    File = 0,
    Dir = 1,
    /// Symlink, junction or mount point. Never followed.
    Link = 2,
    /// Device, socket, FIFO.
    Other = 3,
}

/// The folder could not be opened or fully listed; its totals are a lower bound.
pub const FLAG_READ_ERROR: u8 = 1 << 0;
/// Another hard link to the same file was already counted; this one has size 0.
pub const FLAG_HARDLINK_DUP: u8 = 1 << 1;
/// A folder on a different filesystem than the root; not descended into.
pub const FLAG_OTHER_FS: u8 = 1 << 2;
/// The scan hasn't finished this folder's subtree yet: its totals so far are
/// a lower bound. Never set on a finished scan's tree.
pub const FLAG_SCANNING: u8 = 1 << 3;
/// Deleted since the scan, by [`Tree::remove`]. The node keeps its index but
/// counts for nothing: no size, no items, no children.
pub const FLAG_REMOVED: u8 = 1 << 4;

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Node {
    parent: NodeId,
    first_child: NodeId,
    child_count: u32,
    name_off: u32,
    size: u64,
    alloc: u64,
    items: u32,
    name_len: u16,
    kind: Kind,
    flags: u8,
}

const _: () = assert!(size_of::<Node>() == 40);

impl Node {
    /// Fills index ranges that were reserved but whose listing hasn't arrived yet.
    const PLACEHOLDER: Node = Node {
        parent: 0,
        first_child: 0,
        child_count: 0,
        name_off: 0,
        size: 0,
        alloc: 0,
        items: 0,
        name_len: 0,
        kind: Kind::Other,
        flags: 0,
    };

    /// Logical size in bytes. For folders, the total over the whole subtree.
    #[inline]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Allocated (on-disk) size in bytes. For folders, the total over the whole subtree.
    #[inline]
    pub fn alloc(&self) -> u64 {
        self.alloc
    }

    /// Number of files and folders below this node, at all depths.
    #[inline]
    pub fn items(&self) -> u32 {
        self.items
    }

    #[inline]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    #[inline]
    pub fn flags(&self) -> u8 {
        self.flags
    }

    #[inline]
    pub fn children(&self) -> Range<NodeId> {
        self.first_child..self.first_child + self.child_count
    }
}

/// A child entry handed to [`Tree::attach_children`]. `name_off` is relative
/// to the `names` buffer passed alongside it.
#[derive(Clone, Copy, Debug)]
pub struct NewEntry {
    pub name_off: u32,
    pub name_len: u16,
    pub kind: Kind,
    pub flags: u8,
    pub size: u64,
    pub alloc: u64,
}

pub struct Tree {
    nodes: Vec<Node>,
    /// Every name, concatenated. Bytes are UTF-8 on macOS, arbitrary on
    /// Linux and WTF-8 on Windows (so unpaired surrogates survive).
    names: Vec<u8>,
    /// The root's name is the scanned path, which may exceed `u16` bytes.
    root_name: Box<[u8]>,
}

impl Tree {
    pub fn new(root_name: &[u8]) -> Tree {
        let root = Node {
            kind: Kind::Dir,
            ..Node::PLACEHOLDER
        };
        Tree {
            nodes: vec![root],
            names: Vec::new(),
            root_name: root_name.into(),
        }
    }

    /// Stores the listing of folder `dir` at the pre-reserved index range
    /// starting at `first`, then adds its totals to `dir` and every ancestor.
    ///
    /// Ranges may arrive in any order, but `dir` itself must already be
    /// attached (its parent's listing came first).
    pub fn attach_children(
        &mut self,
        dir: NodeId,
        first: NodeId,
        entries: &[NewEntry],
        names: &[u8],
    ) {
        debug_assert_eq!(
            self.nodes[dir as usize].kind,
            Kind::Dir,
            "listing for unattached or non-folder node {dir}"
        );
        debug_assert_eq!(
            self.nodes[dir as usize].child_count, 0,
            "folder {dir} listed twice"
        );
        debug_assert!(first > dir);
        if entries.is_empty() {
            return;
        }
        let count = u32::try_from(entries.len()).expect("folder has more than u32::MAX entries");
        let end = first
            .checked_add(count)
            .expect("tree exceeds u32::MAX nodes") as usize;
        if self.nodes.len() < end {
            self.nodes.resize(end, Node::PLACEHOLDER);
        }
        let name_base = u32::try_from(self.names.len())
            .ok()
            .filter(|base| base.checked_add(names.len() as u32).is_some())
            .expect("name pool exceeds 4 GiB");
        self.names.extend_from_slice(names);

        let (mut size, mut alloc) = (0u64, 0u64);
        for (slot, e) in self.nodes[first as usize..end].iter_mut().zip(entries) {
            *slot = Node {
                parent: dir,
                first_child: 0,
                child_count: 0,
                name_off: name_base + e.name_off,
                size: e.size,
                alloc: e.alloc,
                items: 0,
                name_len: e.name_len,
                kind: e.kind,
                flags: e.flags,
            };
            // Saturating: sizes may come from raw disk bytes (the MFT
            // scanner), where corruption could otherwise overflow a total.
            size = size.saturating_add(e.size);
            alloc = alloc.saturating_add(e.alloc);
        }
        let d = &mut self.nodes[dir as usize];
        d.first_child = first;
        d.child_count = count;

        let mut id = dir;
        loop {
            let n = &mut self.nodes[id as usize];
            n.size = n.size.saturating_add(size);
            n.alloc = n.alloc.saturating_add(alloc);
            n.items += count;
            if id == ROOT {
                break;
            }
            id = n.parent;
        }
    }

    /// Drops `id` and everything under it, as if it had left the disk, and
    /// takes its totals off every ancestor. Lets the UI show a deletion
    /// without rescanning.
    ///
    /// The node keeps its index, so ids held elsewhere stay valid, but it is
    /// marked [`FLAG_REMOVED`] and left with no size, no items and no
    /// children, so layouts and queries pass over it and its subtree.
    /// Removing [`ROOT`], or a node already removed, does nothing.
    pub fn remove(&mut self, id: NodeId) {
        if id == ROOT || self.nodes[id as usize].flags & FLAG_REMOVED != 0 {
            return;
        }
        let n = &mut self.nodes[id as usize];
        // The node counts for one item itself, on top of its descendants.
        let (size, alloc, items) = (n.size, n.alloc, n.items + 1);
        let mut up = n.parent;
        (n.size, n.alloc, n.items, n.child_count) = (0, 0, 0, 0);
        n.flags |= FLAG_REMOVED;
        loop {
            let a = &mut self.nodes[up as usize];
            // Saturating to mirror `attach_children`: totals that saturated on
            // the way up must not wrap on the way down.
            a.size = a.size.saturating_sub(size);
            a.alloc = a.alloc.saturating_sub(alloc);
            a.items -= items;
            if up == ROOT {
                break;
            }
            up = a.parent;
        }
    }

    pub fn set_flags(&mut self, id: NodeId, flags: u8) {
        self.nodes[id as usize].flags |= flags;
    }

    pub fn clear_flags(&mut self, id: NodeId, flags: u8) {
        self.nodes[id as usize].flags &= !flags;
    }

    /// Releases growth slack once the scan is complete.
    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        false
    }

    #[inline]
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        (id != ROOT).then(|| self.nodes[id as usize].parent)
    }

    pub fn name(&self, id: NodeId) -> &[u8] {
        if id == ROOT {
            return &self.root_name;
        }
        let n = &self.nodes[id as usize];
        &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }

    /// Full path as raw name bytes joined with the platform separator.
    pub fn path(&self, id: NodeId) -> Vec<u8> {
        let mut chain = vec![id];
        while let Some(p) = self.parent(*chain.last().unwrap()) {
            chain.push(p);
        }
        let sep = std::path::MAIN_SEPARATOR as u8;
        let mut out = Vec::new();
        for &id in chain.iter().rev() {
            if !out.is_empty() && *out.last().unwrap() != sep {
                out.push(sep);
            }
            out.extend_from_slice(self.name(id));
        }
        out
    }

    /// Path for display. Invalid sequences (e.g. unpaired surrogates) become U+FFFD.
    pub fn path_lossy(&self, id: NodeId) -> String {
        String::from_utf8_lossy(&self.path(id)).into_owned()
    }

    /// Full path as a real OS path, for opening or revealing the item.
    ///
    /// Unlike [`Tree::path_lossy`] this is exact: a name that isn't valid
    /// Unicode still round-trips, so the path names the file it came from.
    pub fn os_path(&self, id: NodeId) -> std::path::PathBuf {
        let bytes = self.path(id);
        #[cfg(windows)]
        // SAFETY: names are stored in exactly the encoding
        // `OsStr::as_encoded_bytes` produces -- the walker copies them from
        // one, and the MFT reader writes the same WTF-8 out of UTF-16 -- and
        // `path` joins them with an ASCII separator, which is a boundary.
        let name = unsafe { std::ffi::OsString::from_encoded_bytes_unchecked(bytes) };
        #[cfg(not(windows))]
        let name = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes);
        name.into()
    }

    /// The `n` nodes with the largest `key` among those matching `filter`,
    /// largest first. O(len · log n), no allocation beyond the result.
    pub fn top_n(
        &self,
        n: usize,
        filter: impl Fn(NodeId, &Node) -> bool,
        key: impl Fn(&Node) -> u64,
    ) -> Vec<NodeId> {
        if n == 0 {
            return Vec::new();
        }
        let mut heap = BinaryHeap::with_capacity(n + 1);
        for (i, node) in self.nodes.iter().enumerate() {
            let id = i as NodeId;
            if !filter(id, node) {
                continue;
            }
            let k = key(node);
            if heap.len() == n {
                let Reverse((min, _)) = *heap.peek().unwrap();
                if k <= min {
                    continue;
                }
                heap.pop();
            }
            heap.push(Reverse((k, Reverse(id))));
        }
        heap.into_sorted_vec()
            .into_iter()
            .map(|Reverse((_, Reverse(id)))| id)
            .collect()
    }

    /// Heap memory held by the tree, in bytes.
    pub fn heap_bytes(&self) -> usize {
        self.nodes.capacity() * size_of::<Node>() + self.names.capacity() + self.root_name.len()
    }

    pub fn name_bytes(&self) -> usize {
        self.names.len()
    }

    /// Checks every structural and size invariant. Intended for tests.
    pub fn validate(&self) -> Result<(), String> {
        for (i, n) in self.nodes.iter().enumerate() {
            let id = i as NodeId;
            if id != ROOT && n.parent >= id {
                return Err(format!("node {id}: parent {} is not before it", n.parent));
            }
            if id != ROOT
                && n.flags & FLAG_SCANNING != 0
                && self.nodes[n.parent as usize].flags & FLAG_SCANNING == 0
            {
                return Err(format!(
                    "node {id}: still scanning but its parent {} is finished",
                    n.parent
                ));
            }
            if n.child_count == 0 {
                continue;
            }
            if n.kind != Kind::Dir {
                return Err(format!("node {id}: non-folder has children"));
            }
            if n.first_child <= id || (n.first_child + n.child_count) as usize > self.nodes.len() {
                return Err(format!(
                    "node {id}: child range {:?} out of bounds",
                    n.children()
                ));
            }
            let (mut size, mut alloc, mut items) = (0u64, 0u64, 0u32);
            for c in n.children() {
                let child = &self.nodes[c as usize];
                if child.parent != id {
                    return Err(format!(
                        "node {c}: parent is {}, expected {id}",
                        child.parent
                    ));
                }
                // A removed child was subtracted from these totals, so it
                // must not be counted back in. Its own subtree is orphaned
                // and unreachable, and is checked on its own terms below.
                if child.flags & FLAG_REMOVED != 0 {
                    continue;
                }
                size += child.size;
                alloc += child.alloc;
                items += 1 + child.items;
            }
            if n.size < size || n.alloc < alloc || n.items != items {
                return Err(format!(
                    "node {id}: totals size={} alloc={} items={} but children sum to size={size} alloc={alloc} items={items}",
                    n.size, n.alloc, n.items
                ));
            }
        }
        Ok(())
    }
}

/// Appends UTF-16 code units (a Windows or NTFS name) as WTF-8: UTF-8 that
/// also allows unpaired surrogates, matching the bytes of
/// `OsStr::as_encoded_bytes` on Windows.
pub fn push_wtf8(units: impl IntoIterator<Item = u16>, out: &mut Vec<u8>) {
    let mut units = units.into_iter().peekable();
    out.reserve(units.size_hint().0);
    while let Some(unit) = units.next() {
        let unit = unit as u32;
        if unit < 0x80 {
            out.push(unit as u8);
            continue;
        }
        let c = match (unit, units.peek()) {
            (0xD800..0xDC00, Some(&low @ 0xDC00..0xE000)) => {
                units.next();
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
    use super::*;

    const WTF8_CASES: &[&[u16]] = &[
        &[],
        &[b'a' as u16, b'.' as u16, b'x' as u16],
        &[0xE9, 0x4E2D, 0xFFFF],                     // é, 中, max BMP
        &[0xD83D, 0xDE00],                           // 😀 (surrogate pair)
        &[0xD83D],                                   // lone high surrogate
        &[0xDE00, b'z' as u16],                      // lone low surrogate
        &[0xD83D, 0xD83D, 0xDE00],                   // unpaired high, then a pair
        &[0x7F, 0x80, 0x7FF, 0x800, 0xD7FF, 0xE000], // encoding length boundaries
    ];

    #[test]
    fn wtf8_is_utf8_for_valid_utf16() {
        for &wide in WTF8_CASES {
            if let Ok(s) = String::from_utf16(wide) {
                let mut ours = Vec::new();
                push_wtf8(wide.iter().copied(), &mut ours);
                assert_eq!(ours, s.as_bytes(), "input {wide:x?}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn wtf8_matches_std() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        for &wide in WTF8_CASES {
            let mut ours = Vec::new();
            push_wtf8(wide.iter().copied(), &mut ours);
            assert_eq!(
                ours,
                OsString::from_wide(wide).as_encoded_bytes(),
                "input {wide:x?}"
            );
        }
    }

    fn entries(names: &[(&str, Kind, u64)]) -> (Vec<NewEntry>, Vec<u8>) {
        let mut buf = Vec::new();
        let list = names
            .iter()
            .map(|&(name, kind, size)| {
                let e = NewEntry {
                    name_off: buf.len() as u32,
                    name_len: name.len() as u16,
                    kind,
                    flags: 0,
                    size,
                    alloc: size.next_multiple_of(4096),
                };
                buf.extend_from_slice(name.as_bytes());
                e
            })
            .collect();
        (list, buf)
    }

    /// root/{a/{x, y}, b/{z}, f}, with b's listing arriving before a's.
    fn sample() -> Tree {
        let mut t = Tree::new(b"/data");
        let (e, n) = entries(&[
            ("a", Kind::Dir, 0),
            ("b", Kind::Dir, 0),
            ("f", Kind::File, 10),
        ]);
        t.attach_children(ROOT, 1, &e, &n);
        let (e, n) = entries(&[("z", Kind::File, 5000)]);
        t.attach_children(2, 6, &e, &n);
        let (e, n) = entries(&[("x", Kind::File, 100), ("y", Kind::File, 200)]);
        t.attach_children(1, 4, &e, &n);
        t
    }

    #[test]
    fn totals_propagate_bottom_up_regardless_of_arrival_order() {
        let t = sample();
        t.validate().unwrap();
        assert_eq!(t.node(ROOT).size(), 5310);
        assert_eq!(t.node(ROOT).alloc(), 4096 * 3 + 8192);
        assert_eq!(t.node(ROOT).items(), 6);
        assert_eq!(t.node(1).size(), 300);
        assert_eq!(t.node(2).size(), 5000);
        assert_eq!(t.node(1).children(), 4..6);
    }

    #[test]
    fn paths_and_names() {
        let t = sample();
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(t.path_lossy(5), format!("/data{sep}a{sep}y"));
        assert_eq!(t.name(6), b"z");
        assert_eq!(t.parent(6), Some(2));
        assert_eq!(t.parent(ROOT), None);
        assert_eq!(t.os_path(5).as_os_str().as_encoded_bytes(), t.path(5));
    }

    /// A name that isn't valid Unicode survives `os_path` but not `path_lossy`.
    #[test]
    fn os_path_round_trips_an_unpaired_surrogate() {
        let mut t = Tree::new(b"/data");
        let mut name = Vec::new();
        push_wtf8([0xD83D], &mut name);
        let e = [NewEntry {
            name_off: 0,
            name_len: name.len() as u16,
            kind: Kind::File,
            flags: 0,
            size: 1,
            alloc: 1,
        }];
        t.attach_children(ROOT, 1, &e, &name);
        assert_eq!(t.os_path(1).as_os_str().as_encoded_bytes(), t.path(1));
        assert!(t.path_lossy(1).contains('\u{FFFD}'));
    }

    #[test]
    fn top_n_orders_largest_first() {
        let t = sample();
        let files = t.top_n(2, |_, n| n.kind() == Kind::File, Node::size);
        assert_eq!(files, vec![6, 5]);
        let all = t.top_n(100, |_, _| true, Node::size);
        assert_eq!(all.len(), t.len());
        assert_eq!(all[0], ROOT);
    }

    #[test]
    fn validate_catches_a_scanning_folder_under_a_finished_one() {
        let mut t = sample();
        t.set_flags(4, FLAG_SCANNING);
        assert!(t.validate().is_err());
        t.set_flags(1, FLAG_SCANNING);
        t.set_flags(ROOT, FLAG_SCANNING);
        t.validate().unwrap();
        t.clear_flags(1, FLAG_SCANNING);
        assert!(t.validate().is_err());
    }

    #[test]
    fn remove_takes_a_file_off_every_ancestor() {
        let mut t = sample();
        let (root, a) = (t.node(ROOT).size(), t.node(1).size());
        t.remove(5); // root/a/y, 200 bytes
        t.validate().unwrap();
        assert_eq!(t.node(5).size(), 0);
        assert_eq!(t.node(5).flags() & FLAG_REMOVED, FLAG_REMOVED);
        assert_eq!(t.node(1).size(), a - 200);
        assert_eq!(t.node(ROOT).size(), root - 200);
        // One item fewer below both, and the node itself is what went.
        assert_eq!(t.node(1).items(), 1);
        assert_eq!(t.node(ROOT).items(), 5);
    }

    #[test]
    fn remove_takes_a_whole_folder_with_it() {
        let mut t = sample();
        let root = t.node(ROOT).size();
        t.remove(1); // root/a, holding x and y
        t.validate().unwrap();
        assert_eq!(t.node(ROOT).size(), root - 300);
        // The folder, x and y: three items gone.
        assert_eq!(t.node(ROOT).items(), 3);
        assert_eq!(t.node(1).children().len(), 0);
    }

    #[test]
    fn remove_is_idempotent_and_spares_the_root() {
        let mut t = sample();
        let (size, items) = (t.node(ROOT).size(), t.node(ROOT).items());
        t.remove(5);
        t.remove(5); // a second time must not subtract twice
        assert_eq!(t.node(ROOT).size(), size - 200);
        assert_eq!(t.node(ROOT).items(), items - 1);
        t.remove(ROOT);
        assert_eq!(t.node(ROOT).size(), size - 200);
        t.validate().unwrap();
    }

    #[test]
    fn validate_catches_bad_totals() {
        let mut t = sample();
        t.nodes[4].size += 1;
        assert!(t.validate().is_err());
    }
}
