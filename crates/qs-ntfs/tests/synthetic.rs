//! Hand-built MFT records for what the mkntfs image doesn't contain: hard
//! links, extension records, junctions, orphans, DOS names, torn records.

use std::collections::BTreeMap;

use qs_model::{FLAG_HARDLINK_DUP, Kind, ROOT, Tree};
use qs_ntfs::{Geometry, Options, scan};

const CLUSTER: u64 = 4096;
const RECORD: usize = 1024;
const RECORDS: usize = 32;
const MFT_LCN: u64 = 1;

const IN_USE: u16 = 1;
const DIRECTORY: u16 = 2;
const FILE_NAME: u32 = 0x30;
const DATA: u32 = 0x80;
const REPARSE_POINT: u32 = 0xC0;
const WIN32: u8 = 1;
const DOS: u8 = 2;
const JUNCTION: u32 = 0xA000_0003;
const SYMLINK: u32 = 0xA000_000C;

fn file_ref(record: u64, seq: u16) -> u64 {
    record | (seq as u64) << 48
}

struct Record {
    buf: Vec<u8>,
    end: usize,
}

impl Record {
    fn new(seq: u16, flags: u16, base: u64) -> Record {
        let mut buf = vec![0u8; RECORD];
        buf[..4].copy_from_slice(b"FILE");
        buf[4..6].copy_from_slice(&0x30u16.to_le_bytes()); // update sequence array offset
        buf[6..8].copy_from_slice(&3u16.to_le_bytes()); // 1 + two 512-byte blocks
        buf[0x10..0x12].copy_from_slice(&seq.to_le_bytes());
        buf[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes()); // first attribute
        buf[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        buf[0x1C..0x20].copy_from_slice(&(RECORD as u32).to_le_bytes());
        buf[0x20..0x28].copy_from_slice(&base.to_le_bytes());
        Record { buf, end: 0x38 }
    }

    /// Appends an attribute: its `header_len`-byte header, its name, then
    /// `tail` (a resident value or a run list), each 8-byte aligned. `fill`
    /// writes the type-specific header fields given the tail's offset.
    fn attr(
        mut self,
        ty: u32,
        name: &str,
        flags: u16,
        header_len: usize,
        tail: &[u8],
        fill: impl FnOnce(&mut [u8], u16),
    ) -> Record {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let tail_off = (header_len + name.len()).next_multiple_of(8);
        let len = (tail_off + tail.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[9] = (name.len() / 2) as u8;
        a[0x0A..0x0C].copy_from_slice(&(header_len as u16).to_le_bytes());
        a[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
        a[header_len..header_len + name.len()].copy_from_slice(&name);
        a[tail_off..tail_off + tail.len()].copy_from_slice(tail);
        fill(&mut a, tail_off as u16);
        self.buf[self.end..self.end + len].copy_from_slice(&a);
        self.end += len;
        self
    }

    fn resident(self, ty: u32, name: &str, value: &[u8]) -> Record {
        let value_len = value.len() as u32;
        self.attr(ty, name, 0, 0x18, value, |a, off| {
            a[0x10..0x14].copy_from_slice(&value_len.to_le_bytes());
            a[0x14..0x16].copy_from_slice(&off.to_le_bytes());
        })
    }

    /// A first extent (VCN 0) of `alloc` bytes at LCN 1000 (never read).
    /// `on_disk` makes it sparse with that many bytes in use.
    fn non_resident(
        self,
        ty: u32,
        name: &str,
        alloc: u64,
        size: u64,
        on_disk: Option<u64>,
    ) -> Record {
        self.extent(ty, name, 1000, alloc, size, on_disk)
    }

    fn extent(
        self,
        ty: u32,
        name: &str,
        lcn: u16,
        alloc: u64,
        size: u64,
        on_disk: Option<u64>,
    ) -> Record {
        let clusters = alloc.div_ceil(CLUSTER).max(1) as u32;
        // 4-byte length, 2-byte offset, terminator.
        let mut pairs = vec![0x24];
        pairs.extend_from_slice(&clusters.to_le_bytes());
        pairs.extend_from_slice(&lcn.to_le_bytes());
        pairs.push(0);
        let flags = if on_disk.is_some() { 0x8000 } else { 0 };
        self.attr(ty, name, flags, 0x48, &pairs, |a, off| {
            a[8] = 1;
            a[0x20..0x22].copy_from_slice(&off.to_le_bytes());
            a[0x28..0x30].copy_from_slice(&alloc.to_le_bytes());
            a[0x30..0x38].copy_from_slice(&size.to_le_bytes());
            a[0x38..0x40].copy_from_slice(&size.to_le_bytes());
            a[0x40..0x48].copy_from_slice(&on_disk.unwrap_or(alloc).to_le_bytes());
        })
    }

    fn name(self, parent: u64, name: &str, namespace: u8, attributes: u32, reparse: u32) -> Record {
        let units: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut value = vec![0u8; 0x42];
        value[0..8].copy_from_slice(&parent.to_le_bytes());
        value[0x38..0x3C].copy_from_slice(&attributes.to_le_bytes());
        value[0x3C..0x40].copy_from_slice(&reparse.to_le_bytes());
        value[0x40] = (units.len() / 2) as u8;
        value[0x41] = namespace;
        value.extend_from_slice(&units);
        self.resident(FILE_NAME, "", &value)
    }

    fn file(self, parent: u64, name: &str) -> Record {
        self.name(parent, name, WIN32, 0, 0)
    }

    /// Ends the attribute list and stores the record the way it's on disk:
    /// the last two bytes of each block moved into the update sequence array.
    fn finish(mut self) -> Vec<u8> {
        self.buf[self.end..self.end + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let in_use = (self.end as u32 + 8).next_multiple_of(8);
        self.buf[0x18..0x1C].copy_from_slice(&in_use.to_le_bytes());
        self.buf[0x30..0x32].copy_from_slice(&[0x5A, 0xA5]);
        for i in 1..=2 {
            let end = i * 512;
            let (a, b) = (self.buf[end - 2], self.buf[end - 1]);
            self.buf[0x30 + 2 * i] = a;
            self.buf[0x31 + 2 * i] = b;
            self.buf[end - 2..end].copy_from_slice(&[0x5A, 0xA5]);
        }
        self.buf
    }
}

const ROOT_REF: u64 = 5 | 5 << 48;
const SUB: u64 = 17;

fn volume() -> Vec<u8> {
    let mft_bytes = (RECORDS * RECORD) as u64;
    let mut records: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut put = |n: usize, rec: Record| records.insert(n, rec.finish());

    put(
        0,
        Record::new(1, IN_USE, 0).file(ROOT_REF, "$MFT").extent(
            DATA,
            "",
            MFT_LCN as u16,
            mft_bytes,
            mft_bytes,
            None,
        ),
    );
    put(5, Record::new(5, IN_USE | DIRECTORY, 0).file(ROOT_REF, "."));
    // A long name and its DOS alias: one entry.
    put(
        16,
        Record::new(1, IN_USE, 0)
            .name(ROOT_REF, "Long name.txt", WIN32, 0, 0)
            .name(ROOT_REF, "LONGNA~1.TXT", DOS, 0, 0)
            .non_resident(DATA, "", 8192, 5000, None),
    );
    put(
        17,
        Record::new(3, IN_USE | DIRECTORY, 0).file(ROOT_REF, "sub"),
    );
    // Two hard links in different folders.
    put(
        18,
        Record::new(1, IN_USE, 0)
            .file(ROOT_REF, "link1")
            .file(file_ref(SUB, 3), "link2")
            .non_resident(DATA, "", 4096, 3000, None),
    );
    // Sizes in an extension record (as for a file with many attributes):
    // the unnamed stream, a non-resident named stream and a resident one.
    put(19, Record::new(7, IN_USE, 0).file(file_ref(SUB, 3), "big"));
    put(
        20,
        Record::new(1, IN_USE, file_ref(19, 7))
            .non_resident(DATA, "", 1 << 20, 1_000_000, None)
            .non_resident(DATA, "ads", 8192, 8000, None)
            .resident(DATA, "tiny", b"abc"),
    );
    // Its parent reference expects a newer "sub": the entry is an orphan.
    put(
        21,
        Record::new(1, IN_USE, 0)
            .file(file_ref(SUB, 99), "stale")
            .non_resident(DATA, "", 4096, 10, None),
    );
    put(
        22,
        Record::new(1, IN_USE | DIRECTORY, 0)
            .name(ROOT_REF, "junc", WIN32, 0x410, JUNCTION)
            .resident(
                REPARSE_POINT,
                "",
                &[&JUNCTION.to_le_bytes()[..], &[0; 12]].concat(),
            ),
    );
    // Sparse: a mebibyte long, one cluster used.
    put(
        23,
        Record::new(1, IN_USE, 0)
            .file(ROOT_REF, "sparse")
            .non_resident(DATA, "", 1 << 20, 1 << 20, Some(4096)),
    );
    // Torn mid-write (damaged below): skipped and counted.
    put(24, Record::new(1, IN_USE, 0).file(ROOT_REF, "torn"));
    // An extension whose base (record 16) was reused since: ignored.
    put(
        25,
        Record::new(1, IN_USE, file_ref(16, 77)).non_resident(DATA, "junk", 1 << 30, 1 << 30, None),
    );
    // Deleted.
    put(26, Record::new(1, 0, 0).file(ROOT_REF, "deleted"));
    // A symlink whose reparse data is non-resident: the tag comes from its name.
    put(
        27,
        Record::new(1, IN_USE, 0)
            .name(ROOT_REF, "slink", WIN32, 0x400, SYMLINK)
            .non_resident(REPARSE_POINT, "", 4096, 100, None),
    );
    // Its "parent" is a file, not a folder: an orphan.
    put(
        28,
        Record::new(1, IN_USE, 0).file(file_ref(23, 1), "under-a-file"),
    );
    records.get_mut(&24).unwrap()[1022] ^= 0xFF;

    let mut img = vec![0u8; (CLUSTER * MFT_LCN) as usize + RECORDS * RECORD];
    for (n, rec) in records {
        let at = (CLUSTER * MFT_LCN) as usize + n * RECORD;
        img[at..at + RECORD].copy_from_slice(&rec);
    }
    img
}

fn geometry() -> Geometry {
    Geometry {
        cluster_size: CLUSTER,
        record_size: RECORD as u64,
        mft_lcn: MFT_LCN,
    }
}

fn find(tree: &Tree, path: &str) -> u32 {
    (0..tree.len() as u32)
        .find(|&id| tree.path_lossy(id) == path)
        .unwrap_or_else(|| panic!("{path} not in the tree"))
}

#[test]
fn hand_built_records_become_the_expected_tree() {
    let img = volume();
    let (tree, stats) = scan(&img, &geometry(), b"V:", &Options::default(), |_| {}).unwrap();
    tree.validate().unwrap();
    let sep = std::path::MAIN_SEPARATOR;
    let node = |p: &str| tree.node(find(&tree, &p.replace('/', &sep.to_string())));

    let mut root_names: Vec<_> = tree
        .node(ROOT)
        .children()
        .map(|c| String::from_utf8_lossy(tree.name(c)).into_owned())
        .collect();
    root_names.sort();
    assert_eq!(
        root_names,
        [
            "$MFT",
            "Long name.txt",
            "junc",
            "link1",
            "slink",
            "sparse",
            "sub"
        ]
    );

    let long = node("V:/Long name.txt");
    assert_eq!(
        (long.size(), long.alloc()),
        (5000, 8192),
        "DOS alias not listed twice"
    );

    let (l1, l2) = (node("V:/link1"), node("V:/sub/link2"));
    let (first, dup) = if l1.flags() & FLAG_HARDLINK_DUP == 0 {
        (l1, l2)
    } else {
        (l2, l1)
    };
    assert_eq!(
        (first.size(), first.alloc(), first.flags()),
        (3000, 4096, 0)
    );
    assert_eq!(
        (dup.size(), dup.alloc(), dup.flags()),
        (0, 0, FLAG_HARDLINK_DUP)
    );

    let big = node("V:/sub/big");
    assert_eq!((big.size(), big.alloc()), (1_000_000, (1 << 20) + 8192));

    assert_eq!(node("V:/junc").kind(), Kind::Link);
    assert_eq!(node("V:/slink").kind(), Kind::Link);
    assert_eq!(node("V:/slink").alloc(), 0, "only $DATA streams count");
    assert_eq!(node("V:/sub").kind(), Kind::Dir);
    let sparse = node("V:/sparse");
    assert_eq!((sparse.size(), sparse.alloc()), (1 << 20, 4096));

    assert_eq!(stats.bad_records, 1, "the torn record");
    assert_eq!(stats.orphans, 2, "stale and under-a-file");
    assert_eq!(
        (stats.files, stats.dirs),
        (8, 1),
        "links count as files, as in the walker"
    );
    let sub = node("V:/sub");
    assert_eq!(sub.alloc(), big.alloc() + node("V:/sub/link2").alloc());
    assert_eq!(
        tree.node(ROOT).alloc(),
        (RECORDS * RECORD) as u64 + 8192 + 4096 + (1 << 20) + 8192 + 4096,
        "$MFT + long + link1 + big + sparse"
    );
}
