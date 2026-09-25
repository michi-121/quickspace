//! What kind of file a name says it is, and what a folder mostly holds.
//!
//! One table serves the treemap's "By file type" colours and the advisor's
//! summaries, so what the person sees and what the model is told agree. A file
//! is classified by its extension (no I/O); one with no extension, or one the
//! table doesn't know, takes its type from the folder it sits in when that
//! folder says what it is (a browser's `Cache_Data` holds cache entries named
//! by hash, `.git\objects` holds git objects). A folder is summed bottom-up by
//! [`fold`], which visits every folder once with its bytes per type.
//!
//! Types are small numbers: an index into [`TYPES`], whose entries double as
//! the ids the UI knows them by.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::{FLAG_REMOVED, Kind, NodeId, Tree};

/// Type ids, in the order their index refers to. The last two are not kinds of
/// file: [`MIXED`] is a folder with no clear majority, and [`OTHER`] (just
/// before it) is a file whose extension is unknown or missing.
pub const TYPES: [&str; 13] = [
    "video", "image", "audio", "archive", "disk", "document", "code", "data", "binary", "font",
    "temp", "other", "mixed",
];

const CODE: u8 = 6;
const DATA: u8 = 7;
const TEMP: u8 = 10;

/// A file with no extension, or one not in the table.
pub const OTHER: u8 = 11;
/// A folder where no single type holds half of its bytes.
pub const MIXED: u8 = 12;
/// Not worked out: a folder with nothing in it, or a view made without an index.
pub const NONE: u8 = 255;

/// Bytes per type, indexed by type.
pub type Totals = [u64; TYPES.len()];

/// A folder counts as being of a type when that type holds at least this
/// share of its bytes.
const MAJORITY: (u64, u64) = (1, 2);

/// Longest extension looked up. Anything longer is a name, not an extension
/// (`.backup-2024-01-02`).
const MAX_EXT: usize = 12;

/// Extensions per type, space separated, lower case, no dot. A type's list
/// comes before any later one that repeats an extension; a test keeps them
/// from overlapping at all.
const GROUPS: &[(u8, &str)] = &[
    (
        0,
        "mp4 mkv avi mov wmv flv webm m4v mpg mpeg m2ts mts vob rmvb 3gp 3g2 ogv divx asf f4v mxf \
         braw r3d m2v mpv trp yuv",
    ),
    (
        1,
        "jpg jpeg png gif bmp tif tiff webp heic heif svg ico raw cr2 cr3 nef arw dng psd psb xcf \
         ai eps avif jfif tga dds exr hdr pcx orf rw2 raf srw indd kra clip cur ani icns pef x3f \
         jp2 jxl",
    ),
    (
        2,
        "mp3 wav flac aac ogg m4a wma opus aiff aif alac mid midi amr ape wv mka ac3 dts caf mpc \
         weba m4b 3ga",
    ),
    (
        3,
        "zip rar 7z tar gz bz2 xz zst lz4 cab tgz tbz2 txz lzma lz z jar war ear pkg deb rpm apk \
         aab nupkg whl crx xpi vsix ipa egg gem msu snap mar zipx arj lzh sit sitx asar crate \
         jmod",
    ),
    (
        4,
        "iso img vhd vhdx vmdk vdi qcow2 dmg wim esd vmem vmsn vmsd ova mds nrg vfd hdd swm \
         sparseimage",
    ),
    (
        5,
        "pdf doc docx xls xlsx ppt pptx odt ods odp rtf epub mobi azw azw3 djvu pages numbers key \
         one onetoc2 vsd vsdx pub xps docm xlsm pptm dotx xltx potx odg wps",
    ),
    (
        6,
        "txt md rs c h cpp hpp cc cxx hxx cs java kt kts swift go py rb php js mjs cjs jsx ts tsx \
         svelte vue html htm css scss sass less sh bash zsh fish ps1 psm1 psd1 bat cmd lua pl pm \
         r scala sql patch diff tex bib ipynb pyi gradle cmake mk tf hcl proto graphql gql dart ex po pot \
         exs erl hrl hs ml mli clj cljs groovy vb vbs asm s m mm nim zig sln csproj vcxproj \
         props targets rst adoc org d map dockerfile gitignore editorconfig",
    ),
    (
        7,
        "json jsonl ndjson xml yaml yml toml ini cfg conf csv tsv parquet avro orc arrow feather \
         db db3 sqlite sqlite3 mdb accdb pdb dat pak bak idx pack bin rmeta ldb sst blob mdf ndf \
         ldf bson rdb aof kdbx realm plist reg sav pst ost mbox eml msg sqlite-wal sqlite-shm \
         db-wal db-shm gguf safetensors ckpt pt pth onnx h5 hdf5 npy npz pkl pickle tfrecord \
         tflite pck vpk bsp uasset umap uexp ubulk utoc ucas bank wad gcf forge big rpf cpk arc \
         dcx bundle assets resource ress unity3d edb ort model index meta asset rbxm gbx blend \
         blend1 fbx glb gltf stl 3ds dae",
    ),
    (
        8,
        "exe dll so dylib sys msi o obj lib a pyd node wasm rlib app msix msixbundle appx \
         appxbundle mui manifest cat mum inf nls pri winmd drv ocx cpl scr efi com ko elf class \
         lnk ime tlb mof ax rll msp mst exp jsa hsaco",
    ),
    (9, "ttf otf woff woff2 eot fon ttc pfb pfm fnt"),
    (
        10,
        "log tmp temp cache dmp etl crdownload part swp old chk evtx pf pyc pyo tlog idb ipch sdf \
         opendb suo stackdump mdmp hdmp wer blg trace lock ilk",
    ),
];

fn table() -> &'static HashMap<&'static str, u8> {
    static TABLE: OnceLock<HashMap<&'static str, u8>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = HashMap::new();
        for &(kind, list) in GROUPS {
            for ext in list.split_whitespace() {
                map.entry(ext).or_insert(kind);
            }
        }
        map
    })
}

/// Folders that hold cache entries, temporary files, logs and dumps. The files
/// in them are usually named by hash, with no extension.
const TEMP_FOLDERS: &[&str] = &[
    "cache",
    "caches",
    ".cache",
    "cache_data",
    "code cache",
    "gpucache",
    "shadercache",
    "d3dscache",
    "cache2",
    "cachestorage",
    "inetcache",
    "component_crx_cache",
    "scriptcache",
    "cachedextensionvsixs",
    "dawncache",
    "grshadercache",
    "graphitedawncache",
    "webcache",
    "temp",
    "tmp",
    ".tmp",
    "logs",
    "crashdumps",
    "minidump",
    "thumbnails",
];

/// Folders whose extensionless files are database or version-control content.
const DATA_FOLDERS: &[&str] = &[
    ".git",
    ".svn",
    ".hg",
    "blobs",
    "leveldb",
    "indexeddb",
    "local storage",
];

/// The type a folder's name gives the files in it that have none of their own.
fn folder_context(name: &[u8]) -> Option<u8> {
    let is = |list: &[&str]| list.iter().any(|n| name.eq_ignore_ascii_case(n.as_bytes()));
    if is(TEMP_FOLDERS) {
        Some(TEMP)
    } else if is(DATA_FOLDERS)
        // Chrome keeps an IndexedDB's large values in `<origin>.indexeddb.blob`.
        || name.len() > 5 && name[name.len() - 5..].eq_ignore_ascii_case(b".blob")
    {
        Some(DATA)
    } else {
        None
    }
}

/// For every folder, what its own name or the nearest named ancestor says its
/// unrecognised files are ([`NONE`] if nothing does). Parents come before
/// children in the index order, so one forward pass inherits downward. The
/// scanned root counts by the last part of its path, so scanning a cache
/// folder directly is understood too.
fn contexts(tree: &Tree) -> Vec<u8> {
    let mut ctx = vec![NONE; tree.len()];
    let root = tree.name(crate::ROOT);
    let last = root
        .rsplit(|&b| b == b'\\' || b == b'/')
        .find(|s| !s.is_empty());
    ctx[crate::ROOT as usize] = last.and_then(folder_context).unwrap_or(NONE);
    for id in 1..tree.len() as NodeId {
        if tree.node(id).kind() != Kind::Dir {
            continue;
        }
        let parent = tree.parent(id).unwrap_or(crate::ROOT);
        ctx[id as usize] = folder_context(tree.name(id)).unwrap_or(ctx[parent as usize]);
    }
    ctx
}

/// The type of a file from its name; [`OTHER`] when the extension is missing,
/// too long to be one, or not in the table. A dotfile (`.gitignore`) is text.
pub fn classify(name: &[u8]) -> u8 {
    let Some(dot) = name.iter().rposition(|&b| b == b'.') else {
        return OTHER;
    };
    let ext = &name[dot + 1..];
    if ext.is_empty() || ext.len() > MAX_EXT {
        return OTHER;
    }
    if dot == 0 {
        // Nothing before the dot: a config file, unless it is a bare `.ext`.
        return CODE;
    }
    let mut lower = [0u8; MAX_EXT];
    for (slot, b) in lower.iter_mut().zip(ext) {
        *slot = b.to_ascii_lowercase();
    }
    match std::str::from_utf8(&lower[..ext.len()]) {
        Ok(ext) => table().get(ext).copied().unwrap_or(OTHER),
        Err(_) => OTHER,
    }
}

/// The type that holds a majority of `totals`, [`MIXED`] if none does, and
/// [`NONE`] for an empty folder.
pub fn dominant(totals: &Totals) -> u8 {
    let sum = totals.iter().fold(0u64, |a, &b| a.saturating_add(b));
    if sum == 0 {
        return NONE;
    }
    let (top, &best) = totals
        .iter()
        .enumerate()
        .max_by_key(|&(i, &v)| (v, std::cmp::Reverse(i)))
        .expect("totals is never empty");
    // best / sum >= MAJORITY, without dividing or overflowing.
    if u128::from(best) * u128::from(MAJORITY.1) >= u128::from(sum) * u128::from(MAJORITY.0) {
        top as u8
    } else {
        MIXED
    }
}

/// What [`fold`] reports.
pub enum Visit<'a> {
    /// A file and its type.
    File(NodeId, u8),
    /// A folder and the bytes per type of everything below it.
    Dir(NodeId, &'a Totals),
}

/// Walks every folder once, children before parents, and reports each file
/// and, after all its contents, each folder.
///
/// A folder's children always have larger indexes than it does, so visiting
/// indexes downward sees every folder after all of its subfolders. Only the
/// totals of folders whose parent hasn't been visited yet are alive at any
/// moment, so memory stays near one tree level's worth, not one per folder.
/// Removed items and their subtrees are skipped; links and devices carry no
/// type.
pub fn fold(tree: &Tree, mut visit: impl FnMut(Visit<'_>)) {
    let ctx = contexts(tree);
    let mut pending: Vec<Option<Box<Totals>>> = vec![None; tree.len()];
    for id in (0..tree.len() as NodeId).rev() {
        let node = tree.node(id);
        if node.kind() != Kind::Dir || node.flags() & FLAG_REMOVED != 0 {
            continue;
        }
        let mut totals: Totals = [0; TYPES.len()];
        for c in node.children() {
            let child = tree.node(c);
            if child.flags() & FLAG_REMOVED != 0 {
                continue;
            }
            match child.kind() {
                Kind::File => {
                    let mut kind = classify(tree.name(c));
                    if kind == OTHER && ctx[id as usize] != NONE {
                        kind = ctx[id as usize];
                    }
                    visit(Visit::File(c, kind));
                    totals[kind as usize] = totals[kind as usize].saturating_add(child.alloc());
                }
                Kind::Dir => {
                    if let Some(sub) = pending[c as usize].take() {
                        for (t, s) in totals.iter_mut().zip(sub.iter()) {
                            *t = t.saturating_add(*s);
                        }
                    }
                }
                Kind::Link | Kind::Other => {}
            }
        }
        visit(Visit::Dir(id, &totals));
        if id != crate::ROOT && totals.iter().any(|&t| t > 0) {
            pending[id as usize] = Some(Box::new(totals));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewEntry, ROOT};
    use std::collections::{HashSet, VecDeque};

    fn id(name: &str) -> u8 {
        TYPES.iter().position(|t| *t == name).unwrap() as u8
    }

    #[test]
    fn extensions_are_classified_case_blind() {
        assert_eq!(classify(b"clip.MKV"), id("video"));
        assert_eq!(classify(b"a.b.c.png"), id("image"));
        assert_eq!(classify(b"lib.dll"), id("binary"));
        assert_eq!(classify(b"en-US.mui"), id("binary"));
        assert_eq!(classify(b"chrome.sqlite-wal"), id("data"));
        assert_eq!(classify(b"weights.gguf"), id("data"));
    }

    #[test]
    fn unknown_and_missing_extensions_are_other() {
        assert_eq!(classify(b"README"), OTHER);
        assert_eq!(classify(b"trailing."), OTHER);
        assert_eq!(classify(b"x.zzzz"), OTHER);
        assert_eq!(classify(b"x.verylongextension"), OTHER);
        assert_eq!(classify(b"f_0001a2"), OTHER);
        assert_eq!(classify(&[0xff, 0xfe, b'.', 0xc3, 0x28]), OTHER);
    }

    /// Builds `tree` breadth first from `(parent, first child, entries)` steps.
    fn attach(tree: &mut Tree, dir: NodeId, first: NodeId, list: &[(&str, Kind)]) {
        let mut names = Vec::new();
        let entries: Vec<NewEntry> = list
            .iter()
            .map(|&(n, kind)| {
                let off = names.len() as u32;
                names.extend_from_slice(n.as_bytes());
                NewEntry {
                    name_off: off,
                    name_len: n.len() as u16,
                    kind,
                    flags: 0,
                    size: 10,
                    alloc: 10,
                }
            })
            .collect();
        tree.attach_children(dir, first, &entries, &names);
    }

    fn file_types(tree: &Tree) -> HashMap<String, u8> {
        let mut seen = HashMap::new();
        fold(tree, |v| {
            if let Visit::File(id, kind) = v {
                seen.insert(String::from_utf8_lossy(tree.name(id)).into_owned(), kind);
            }
        });
        seen
    }

    #[test]
    fn unrecognised_files_take_the_type_of_the_folder_they_are_in() {
        use Kind::{Dir, File};
        let mut tree = Tree::new(br"C:\Users\me");
        // Chrome/Cache/Cache_Data/{f_0001, a.png, note}, .git/objects/ab/0123, plain/f_0002
        attach(
            &mut tree,
            ROOT,
            1,
            &[("Chrome", Dir), (".git", Dir), ("plain", Dir)],
        );
        attach(&mut tree, 1, 4, &[("Cache", Dir)]);
        attach(&mut tree, 2, 5, &[("objects", Dir)]);
        attach(&mut tree, 3, 6, &[("f_0002", File)]);
        attach(&mut tree, 4, 7, &[("Cache_Data", Dir)]);
        attach(&mut tree, 5, 8, &[("ab", Dir)]);
        attach(
            &mut tree,
            7,
            9,
            &[("f_0001", File), ("a.png", File), ("note", File)],
        );
        attach(&mut tree, 8, 12, &[("0123", File)]);
        tree.validate().unwrap();

        let seen = file_types(&tree);
        assert_eq!(
            seen["f_0001"],
            id("temp"),
            "a hash-named file in a cache folder"
        );
        assert_eq!(seen["note"], id("temp"));
        assert_eq!(
            seen["a.png"],
            id("image"),
            "a known extension wins over the folder"
        );
        assert_eq!(seen["0123"], id("data"), "a git object");
        assert_eq!(
            seen["f_0002"], OTHER,
            "nothing about the folder says what it is"
        );
    }

    #[test]
    fn a_scanned_cache_folder_gives_its_files_the_context_too() {
        let mut tree = Tree::new(br"C:\Users\me\AppData\Local\Edge\Cache_Data");
        attach(&mut tree, ROOT, 1, &[("f_000123", Kind::File)]);
        assert_eq!(file_types(&tree)["f_000123"], id("temp"));
    }

    #[test]
    fn dotfiles_are_text_config() {
        assert_eq!(classify(b".gitignore"), id("code"));
        assert_eq!(classify(b".bashrc"), id("code"));
    }

    #[test]
    fn the_groups_do_not_overlap() {
        let mut seen = HashSet::new();
        for &(_, list) in GROUPS {
            for ext in list.split_whitespace() {
                assert!(seen.insert(ext), "{ext} is listed twice");
                assert!(ext.len() <= MAX_EXT, "{ext} is too long to ever match");
                assert_eq!(ext, ext.to_ascii_lowercase());
            }
        }
        // Every group index names a real kind of file.
        assert!(GROUPS.iter().all(|&(k, _)| k < OTHER));
    }

    #[test]
    fn dominant_needs_a_majority() {
        let mut t: Totals = [0; TYPES.len()];
        assert_eq!(dominant(&t), NONE);
        t[0] = 60;
        t[1] = 40;
        assert_eq!(dominant(&t), 0);
        t[0] = 50;
        t[1] = 50;
        assert_eq!(
            dominant(&t),
            0,
            "exactly half is a majority; ties go to the lower type"
        );
        t[0] = 40;
        t[1] = 35;
        t[2] = 25;
        assert_eq!(dominant(&t), MIXED);
        t = [0; TYPES.len()];
        t[OTHER as usize] = u64::MAX;
        t[0] = u64::MAX;
        assert_eq!(dominant(&t), 0, "no overflow at the top of the range");
    }

    /// root: media/{a.mp4 (900), b.jpg (100)}, mixed/{x.mp4 (10), y.zip (10)},
    /// gone/{z.mp4 (1000)} (removed), notes.txt (5)
    #[test]
    fn folds_bottom_up_and_skips_removed_folders() {
        let mut tree = Tree::new(b"root");
        let mut names = Vec::new();
        let entries = |list: &[(&str, Kind, u64)], names: &mut Vec<u8>| -> Vec<NewEntry> {
            names.clear();
            list.iter()
                .map(|&(n, kind, size)| {
                    let off = names.len() as u32;
                    names.extend_from_slice(n.as_bytes());
                    NewEntry {
                        name_off: off,
                        name_len: n.len() as u16,
                        kind,
                        flags: 0,
                        size,
                        alloc: size,
                    }
                })
                .collect()
        };
        let top = entries(
            &[
                ("media", Kind::Dir, 0),
                ("mixed", Kind::Dir, 0),
                ("gone", Kind::Dir, 0),
                ("notes.txt", Kind::File, 5),
            ],
            &mut names,
        );
        tree.attach_children(ROOT, 1, &top, &names);
        let media = entries(
            &[("a.mp4", Kind::File, 900), ("b.jpg", Kind::File, 100)],
            &mut names,
        );
        tree.attach_children(1, 5, &media, &names);
        let mixed = entries(
            &[("x.mp4", Kind::File, 10), ("y.zip", Kind::File, 10)],
            &mut names,
        );
        tree.attach_children(2, 7, &mixed, &names);
        let gone = entries(&[("z.mp4", Kind::File, 1000)], &mut names);
        tree.attach_children(3, 9, &gone, &names);
        tree.remove(3);
        tree.validate().unwrap();

        let mut folders = HashMap::new();
        let mut files = VecDeque::new();
        fold(&tree, |v| match v {
            Visit::File(n, k) => files.push_back((n, k)),
            Visit::Dir(n, t) => {
                folders.insert(n, dominant(t));
            }
        });
        assert_eq!(folders[&1], id("video"), "900 of 1000");
        assert_eq!(folders[&2], id("video"), "10 of 20 is half");
        assert_eq!(
            folders[&ROOT],
            id("video"),
            "910 of 1025, the removed folder's video not counted"
        );
        assert!(
            !files.iter().any(|&(n, _)| n == 9),
            "removed files are not visited"
        );
        assert!(files.iter().any(|&(n, k)| n == 8 && k == id("archive")));
    }
}
