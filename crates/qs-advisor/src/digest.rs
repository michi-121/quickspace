//! A bounded summary of a scanned tree: the few hundred items a model needs to
//! advise on cleanup, whatever the size of the drive.
//!
//! Four things put an item on the list: it is among the largest folders
//! (found best-first, so the list reads as an outline of where the space
//! goes), it is among the largest files, its name matches a known
//! reclaimable pattern ([`crate::rules`]), or it looks like one of several
//! copies of the same file. Every item gets a numeric id, and the model
//! answers in ids. It never writes a path, so nothing it says can point at a
//! file the scan didn't show, and the delete that follows is keyed by node
//! like every other delete in the app.
//!
//! A path and a size are often not enough to tell what a folder is, so each
//! folder also says what kinds of file it mostly holds and names its biggest
//! entries. That is names, sizes and ages, like the rest; never contents.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::time::SystemTime;

use qs_model::filetype::{self, TYPES, Totals, Visit};
use qs_model::{FLAG_REMOVED, Kind, NodeId, ROOT, Tree};
use serde_json::{Value, json};

use crate::rules;

const MIB: u64 = 1 << 20;

#[derive(Clone, Debug)]
pub struct Options {
    /// Largest folders to list, found best-first from the root.
    pub max_folders: usize,
    pub max_files: usize,
    /// Pattern matches to list, largest first.
    pub max_hits: usize,
    /// Smallest item a pattern match is reported for.
    pub min_hit_bytes: u64,
    /// Smallest file the "largest files" list reaches down to.
    pub min_file_bytes: u64,
    /// Sets of same-named, same-sized files to list, most wasted space first.
    pub max_dupe_groups: usize,
    /// Smallest file worth calling a duplicate.
    pub min_dupe_bytes: u64,
    /// The biggest entries named inside each listed folder.
    pub max_inside: usize,
    /// Names to hide from what leaves the machine, wherever they appear as a
    /// path segment.
    pub user_names: Vec<String>,
    /// What file ages are measured against.
    pub now: SystemTime,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            max_folders: 60,
            max_files: 60,
            max_hits: 80,
            min_hit_bytes: 16 * MIB,
            min_file_bytes: 32 * MIB,
            max_dupe_groups: 12,
            min_dupe_bytes: 16 * MIB,
            max_inside: 4,
            user_names: Vec::new(),
            now: SystemTime::now(),
        }
    }
}

/// The names to redact for the person running this process: the account name
/// and the home folder's name, which often differ.
pub fn current_user_names() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for var in ["USERNAME", "USER", "LOGNAME"] {
        out.extend(std::env::var(var).ok());
    }
    for var in ["USERPROFILE", "HOME"] {
        let home = std::env::var_os(var).map(std::path::PathBuf::from);
        out.extend(
            home.as_deref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned()),
        );
    }
    out.retain(|n| !n.trim().is_empty());
    out.sort_by_key(|n| n.to_lowercase());
    out.dedup_by_key(|n| n.to_lowercase());
    out
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub node: NodeId,
    pub parent: NodeId,
    pub name: String,
    /// The real path, for the person's own screen. What is sent is
    /// [`Redactor::apply`] of it.
    pub path: String,
    pub kind: Kind,
    /// Size on disk.
    pub bytes: u64,
    /// Items below a folder.
    pub items: u32,
    /// Days since a file was last modified; `None` for folders and for files
    /// that couldn't be read.
    pub age_days: Option<u32>,
    /// Folders: days since an entry was last added to or removed from it
    /// directly. Editing a file in place doesn't count.
    pub changed_days: Option<u32>,
    /// Folders: what kinds of file hold most of its bytes, as a type id and a
    /// percentage, largest first.
    pub contents: Vec<(&'static str, u8)>,
    /// Folders: its biggest direct entries.
    pub inside: Vec<Inside>,
    /// Files that look like copies of each other (same name and size) share a
    /// number.
    pub duplicate_group: Option<u32>,
    /// Why the item is on the list.
    pub why: Vec<String>,
    pub protected: bool,
}

/// One of the biggest entries directly inside a listed folder.
#[derive(Clone, Debug)]
pub struct Inside {
    pub name: String,
    pub kind: Kind,
    pub bytes: u64,
    pub age_days: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct TypeTotal {
    pub ext: String,
    /// The kind of file it names, a [`qs_model::filetype`] id.
    pub kind: &'static str,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug)]
pub struct Digest {
    pub root: String,
    pub total_bytes: u64,
    pub total_items: u32,
    /// The largest entries directly under the root.
    pub top_level: Vec<(String, Kind, u64)>,
    pub types: Vec<TypeTotal>,
    /// Bytes per kind of file over the whole scan, largest first.
    pub by_kind: Vec<(&'static str, u64)>,
    /// A candidate's id is its index.
    pub candidates: Vec<Candidate>,
    redactor: Redactor,
}

/// Takes what identifies the person out of text before it leaves the machine:
/// their account name (as `<user>`) and any email address (as `<email>`, which
/// mail clients put in the names of their data files).
#[derive(Clone, Debug, Default)]
pub struct Redactor {
    names: Vec<String>,
}

impl Redactor {
    pub fn new(names: &[String]) -> Redactor {
        Redactor {
            names: names.iter().filter(|n| !n.is_empty()).cloned().collect(),
        }
    }

    /// Names are matched as whole path segments only: `C:\Users\me\me.txt`
    /// keeps `me.txt`.
    pub fn apply<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match (self.redact_names(text), redact_emails(text)) {
            (Cow::Borrowed(_), Cow::Borrowed(_)) => Cow::Borrowed(text),
            (Cow::Owned(named), Cow::Borrowed(_)) => Cow::Owned(named),
            // Emails first, so a name inside an address isn't half-replaced.
            (_, Cow::Owned(mailed)) => Cow::Owned(self.redact_names(&mailed).into_owned()),
        }
    }

    fn redact_names<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let hit = |seg: &str| self.names.iter().any(|n| seg.eq_ignore_ascii_case(n));
        if self.names.is_empty() || !text.split(['\\', '/']).any(&hit) {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(text.len());
        let mut seg_start = 0;
        for (i, c) in text.char_indices() {
            if c == '\\' || c == '/' {
                push_segment(&mut out, &text[seg_start..i], &hit);
                out.push(c);
                seg_start = i + 1;
            }
        }
        push_segment(&mut out, &text[seg_start..], &hit);
        Cow::Owned(out)
    }
}

fn push_segment(out: &mut String, seg: &str, hit: &impl Fn(&str) -> bool) {
    out.push_str(if hit(seg) { "<user>" } else { seg });
}

/// Replaces email addresses with `<email>`, keeping the last dot-separated
/// label: in `name@example.com.ost` that is `.ost`, which says what kind of
/// file it is and identifies no one. (In a bare address it is the top-level
/// domain, which doesn't either.)
fn redact_emails(text: &str) -> Cow<'_, str> {
    if !text.contains('@') {
        return Cow::Borrowed(text);
    }
    let local_char = |c: char| c.is_alphanumeric() || "._%+-".contains(c);
    let domain_char = |c: char| c.is_alphanumeric() || ".-".contains(c);

    let mut out = String::with_capacity(text.len());
    let mut copied = 0; // text[..copied] is already in `out`
    for (at, _) in text.match_indices('@') {
        if at < copied {
            continue; // inside an address already replaced
        }
        let start = text[copied..at]
            .char_indices()
            .rev()
            .take_while(|&(_, c)| local_char(c))
            .last()
            .map_or(at, |(i, _)| copied + i);
        let domain = &text[at + 1..];
        let end = at + 1 + domain.find(|c| !domain_char(c)).unwrap_or(domain.len());
        let address = text[at + 1..end].trim_end_matches('.');
        // A local part, and a domain with a dot in it that isn't the first
        // or last character.
        let Some(last_dot) = address
            .rfind('.')
            .filter(|&d| d > 0 && d + 1 < address.len())
        else {
            continue;
        };
        if start == at {
            continue;
        }
        out.push_str(&text[copied..start]);
        out.push_str("<email>");
        copied = at + 1 + last_dot;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

impl Digest {
    pub fn build(tree: &Tree, opts: &Options) -> Digest {
        let dead = dead_nodes(tree);
        let root = tree.node(ROOT);
        let total = root.alloc();

        let mut why: HashMap<NodeId, Vec<String>> = HashMap::new();
        let mut note = |id: NodeId, reason: &str| {
            let reasons = why.entry(id).or_default();
            if !reasons.iter().any(|r| r == reason) {
                reasons.push(reason.to_string());
            }
        };

        for id in outline(tree, &dead, total, opts) {
            note(id, "large folder");
        }
        for id in tree.top_n(
            opts.max_files,
            |id, n| {
                n.kind() == Kind::File && n.alloc() >= opts.min_file_bytes && !dead[id as usize]
            },
            |n| n.alloc(),
        ) {
            note(id, "large file");
        }
        for (id, label) in pattern_hits(tree, &dead, opts) {
            note(id, &format!("looks like: {label}"));
        }
        let mut group_of: HashMap<NodeId, u32> = HashMap::new();
        for (g, copies) in duplicate_groups(tree, &dead, opts).into_iter().enumerate() {
            for &id in &copies {
                note(
                    id,
                    &format!(
                        "possible duplicate: {} files share this name and size",
                        copies.len()
                    ),
                );
                group_of.insert(id, g as u32);
            }
        }

        let mut ids: Vec<NodeId> = why.keys().copied().collect();
        ids.sort_by_key(|&id| (Reverse(tree.node(id).alloc()), id));

        // What each listed folder holds, and the whole scan, from one pass.
        let wanted: HashSet<NodeId> = ids
            .iter()
            .copied()
            .filter(|&id| tree.node(id).kind() == Kind::Dir)
            .collect();
        let mut held: HashMap<NodeId, Totals> = HashMap::new();
        let mut overall: Totals = [0; TYPES.len()];
        filetype::fold(tree, |visit| {
            if let Visit::Dir(id, totals) = visit {
                if id == ROOT {
                    overall = *totals;
                }
                if wanted.contains(&id) {
                    held.insert(id, *totals);
                }
            }
        });

        let candidates = ids
            .into_iter()
            .map(|id| {
                let node = tree.node(id);
                let path = tree.path_lossy(id);
                let is_dir = node.kind() == Kind::Dir;
                Candidate {
                    node: id,
                    parent: tree.parent(id).unwrap_or(ROOT),
                    name: String::from_utf8_lossy(tree.name(id)).into_owned(),
                    protected: rules::is_protected(&path),
                    age_days: (node.kind() == Kind::File)
                        .then(|| age_days(tree, id, opts.now))
                        .flatten(),
                    changed_days: is_dir.then(|| age_days(tree, id, opts.now)).flatten(),
                    contents: held.get(&id).map(shares).unwrap_or_default(),
                    inside: if is_dir {
                        inside(tree, &dead, id, opts)
                    } else {
                        Vec::new()
                    },
                    duplicate_group: group_of.get(&id).copied(),
                    path,
                    kind: node.kind(),
                    bytes: node.alloc(),
                    items: node.items(),
                    why: why.remove(&id).unwrap_or_default(),
                }
            })
            .collect();

        Digest {
            root: tree.path_lossy(ROOT),
            total_bytes: total,
            total_items: root.items(),
            top_level: top_level(tree, &dead),
            types: type_totals(tree, &dead),
            by_kind: kind_totals(&overall),
            candidates,
            redactor: Redactor::new(&opts.user_names),
        }
    }

    pub fn redactor(&self) -> &Redactor {
        &self.redactor
    }

    /// The exact text sent to the model as the user message, and shown in the
    /// consent dialog. One candidate per line, so a person can read it.
    pub fn payload(&self) -> String {
        let r = &self.redactor;
        let top: Vec<Value> = self
            .top_level
            .iter()
            .map(|(name, kind, bytes)| {
                json!({ "name": r.apply(name), "kind": kind_word(*kind), "bytes": bytes })
            })
            .collect();
        let types: Vec<Value> = self
            .types
            .iter()
            .map(|t| json!({ "ext": t.ext, "kind": t.kind, "bytes": t.bytes, "files": t.files }))
            .collect();
        let by_kind: serde_json::Map<String, Value> = self
            .by_kind
            .iter()
            .map(|&(kind, bytes)| (kind.to_string(), json!(bytes)))
            .collect();

        let mut out = String::new();
        out.push_str("{\n");
        let head = json!({
            "os": std::env::consts::OS,
            "scanned": r.apply(&self.root),
            "total_bytes": self.total_bytes,
            "total_items": self.total_items,
            "top_level": top,
            "by_kind": by_kind,
            "file_types": types,
        });
        // The head's braces are dropped so the candidates can follow in the
        // same object.
        let head = serde_json::to_string(&head).unwrap();
        out.push_str(&head[1..head.len() - 1]);
        out.push_str(",\n\"candidates\": [\n");
        for (id, c) in self.candidates.iter().enumerate() {
            let mut entry = serde_json::Map::new();
            entry.insert("id".into(), json!(id));
            entry.insert("kind".into(), json!(kind_word(c.kind)));
            entry.insert("path".into(), json!(r.apply(&c.path)));
            entry.insert("bytes".into(), json!(c.bytes));
            if c.kind == Kind::Dir {
                entry.insert("items".into(), json!(c.items));
                if let Some(days) = c.changed_days {
                    entry.insert("changed_days".into(), json!(days));
                }
                if !c.contents.is_empty() {
                    let shares: serde_json::Map<String, Value> = c
                        .contents
                        .iter()
                        .map(|&(kind, percent)| (kind.to_string(), json!(percent)))
                        .collect();
                    entry.insert("contents".into(), Value::Object(shares));
                }
                if !c.inside.is_empty() {
                    let biggest: Vec<Value> = c
                        .inside
                        .iter()
                        .map(|e| {
                            let mut m = serde_json::Map::new();
                            m.insert("name".into(), json!(r.apply(&e.name)));
                            m.insert("kind".into(), json!(kind_word(e.kind)));
                            m.insert("bytes".into(), json!(e.bytes));
                            if let Some(days) = e.age_days {
                                m.insert("age_days".into(), json!(days));
                            }
                            Value::Object(m)
                        })
                        .collect();
                    entry.insert("largest_inside".into(), Value::Array(biggest));
                }
            }
            if let Some(days) = c.age_days {
                entry.insert("age_days".into(), json!(days));
            }
            if let Some(group) = c.duplicate_group {
                entry.insert("duplicate_group".into(), json!(group));
            }
            entry.insert("listed_because".into(), json!(c.why));
            if c.protected {
                entry.insert("protected".into(), json!(true));
            }
            if id > 0 {
                out.push_str(",\n");
            }
            out.push_str(&serde_json::to_string(&entry).unwrap());
        }
        out.push_str("\n]\n}");
        out
    }
}

fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::Dir => "folder",
        Kind::File => "file",
        Kind::Link => "link",
        Kind::Other => "other",
    }
}

/// Which nodes are gone from the tree: removed themselves, or below a removed
/// folder. `Tree::remove` keeps a removed folder's descendants in the arena
/// with their sizes, so a scan over all nodes would count them.
fn dead_nodes(tree: &Tree) -> Vec<bool> {
    let mut dead = vec![false; tree.len()];
    for (i, n) in tree.nodes().iter().enumerate().skip(1) {
        let parent = tree.parent(i as NodeId).unwrap_or(ROOT);
        dead[i] = n.flags() & FLAG_REMOVED != 0 || dead[parent as usize];
    }
    dead
}

/// The largest folders, reached by always expanding the largest one not yet
/// expanded.
///
/// A folder that is nearly all one item ([`passes_through`]) is expanded but
/// not listed: the item says the same thing, and without this a single deep
/// chain (`...\EBWebView\Default\IndexedDB\x.blob\3\00`) uses the whole list.
fn outline(tree: &Tree, dead: &[bool], total: u64, opts: &Options) -> Vec<NodeId> {
    let floor = (total / 500).max(8 * MIB);
    let max = opts.max_folders;
    let mut heap = BinaryHeap::new();
    let push_children = |heap: &mut BinaryHeap<(u64, Reverse<NodeId>)>, of: NodeId| {
        for c in tree.node(of).children() {
            let n = tree.node(c);
            if n.kind() == Kind::Dir && n.alloc() >= floor && !dead[c as usize] {
                heap.push((n.alloc(), Reverse(c)));
            }
        }
    };
    push_children(&mut heap, ROOT);

    let mut out = Vec::new();
    while out.len() < max {
        let Some((_, Reverse(id))) = heap.pop() else {
            break;
        };
        push_children(&mut heap, id);
        if !passes_through(tree, dead, id, floor, opts.min_file_bytes) {
            out.push(id);
        }
    }
    out
}

/// Whether one child holds at least 90% of the folder, and will be listed
/// itself (a folder above the outline's floor, or a file big enough for the
/// large-file list).
fn passes_through(tree: &Tree, dead: &[bool], id: NodeId, floor: u64, min_file: u64) -> bool {
    let all = tree.node(id).alloc();
    let Some(big) = tree
        .node(id)
        .children()
        .filter(|&c| !dead[c as usize])
        .max_by_key(|&c| tree.node(c).alloc())
    else {
        return false;
    };
    let n = tree.node(big);
    let listed = match n.kind() {
        Kind::Dir => n.alloc() >= floor,
        Kind::File => n.alloc() >= min_file,
        _ => false,
    };
    listed && n.alloc().saturating_mul(10) >= all.saturating_mul(9)
}

/// Items whose name matches a known reclaimable pattern, largest first, with
/// nested matches folded into the outermost one.
fn pattern_hits(tree: &Tree, dead: &[bool], opts: &Options) -> Vec<(NodeId, &'static str)> {
    let mut hits: Vec<(u64, NodeId, &'static str)> = Vec::new();
    for (i, n) in tree.nodes().iter().enumerate().skip(1) {
        // The size test first: it discards nearly every node before any
        // name is looked at.
        if n.alloc() < opts.min_hit_bytes || dead[i] {
            continue;
        }
        if let Some(label) = rules::matches(tree, i as NodeId) {
            hits.push((n.alloc(), i as NodeId, label));
        }
    }
    let all: HashSet<NodeId> = hits.iter().map(|h| h.1).collect();
    hits.retain(|&(_, id, _)| {
        let mut at = id;
        while let Some(parent) = tree.parent(at) {
            if all.contains(&parent) {
                return false;
            }
            at = parent;
        }
        true
    });
    hits.sort_by_key(|&(bytes, id, _)| (Reverse(bytes), id));
    hits.truncate(opts.max_hits);
    hits.into_iter().map(|(_, id, label)| (id, label)).collect()
}

/// Files big enough to matter that share a name and a size, in sets of two or
/// more, most wasted space first. The same name and size isn't proof of the
/// same contents, so the model is told these are only possible copies. Files
/// under a protected path are left out: an operating system keeps many
/// identical files on purpose.
fn duplicate_groups(tree: &Tree, dead: &[bool], opts: &Options) -> Vec<Vec<NodeId>> {
    /// Copies named per set; the rest add no information.
    const MAX_COPIES: usize = 6;

    let mut by_key: HashMap<(u64, String), Vec<NodeId>> = HashMap::new();
    for (i, n) in tree.nodes().iter().enumerate().skip(1) {
        // The size test first, so a name is only decoded for the few big files.
        if n.kind() != Kind::File || n.alloc() < opts.min_dupe_bytes || dead[i] {
            continue;
        }
        let name = String::from_utf8_lossy(tree.name(i as NodeId)).to_lowercase();
        by_key
            .entry((n.alloc(), name))
            .or_default()
            .push(i as NodeId);
    }
    let mut groups: Vec<(u64, Vec<NodeId>)> = by_key
        .into_iter()
        .filter(|(_, copies)| copies.len() > 1)
        .filter_map(|((bytes, _), mut copies)| {
            copies.retain(|&id| !rules::is_protected(&tree.path_lossy(id)));
            copies.truncate(MAX_COPIES);
            (copies.len() > 1).then(|| (bytes * (copies.len() as u64 - 1), copies))
        })
        .collect();
    groups.sort_by_key(|(wasted, copies)| (Reverse(*wasted), copies[0]));
    groups.truncate(opts.max_dupe_groups);
    groups.into_iter().map(|(_, copies)| copies).collect()
}

/// The biggest direct entries of a folder, biggest first. Entries under 1 MiB
/// or 1% of the folder are noise for the purpose of saying what it is.
fn inside(tree: &Tree, dead: &[bool], id: NodeId, opts: &Options) -> Vec<Inside> {
    let floor = (tree.node(id).alloc() / 100).max(MIB);
    let mut kids: Vec<NodeId> = tree
        .node(id)
        .children()
        .filter(|&c| {
            let n = tree.node(c);
            matches!(n.kind(), Kind::File | Kind::Dir) && n.alloc() >= floor && !dead[c as usize]
        })
        .collect();
    kids.sort_by_key(|&c| (Reverse(tree.node(c).alloc()), c));
    kids.truncate(opts.max_inside);
    kids.into_iter()
        .map(|c| {
            let n = tree.node(c);
            Inside {
                name: String::from_utf8_lossy(tree.name(c)).into_owned(),
                kind: n.kind(),
                bytes: n.alloc(),
                age_days: age_days(tree, c, opts.now),
            }
        })
        .collect()
}

/// Up to three kinds of file with at least 5% of a folder's bytes, as whole
/// percentages, largest first.
fn shares(totals: &Totals) -> Vec<(&'static str, u8)> {
    let sum: u64 = totals.iter().fold(0, |a, &b| a.saturating_add(b));
    if sum == 0 {
        return Vec::new();
    }
    let mut rows: Vec<(&'static str, u8)> = totals
        .iter()
        .enumerate()
        .filter(|&(_, &bytes)| bytes > 0)
        .map(|(i, &bytes)| (TYPES[i], (u128::from(bytes) * 100 / u128::from(sum)) as u8))
        .filter(|&(_, percent)| percent >= 5)
        .collect();
    rows.sort_by_key(|&(_, percent)| Reverse(percent));
    rows.truncate(3);
    rows
}

fn kind_totals(totals: &Totals) -> Vec<(&'static str, u64)> {
    let mut rows: Vec<(&'static str, u64)> = totals
        .iter()
        .enumerate()
        .filter(|&(_, &bytes)| bytes > 0)
        .map(|(i, &bytes)| (TYPES[i], bytes))
        .collect();
    rows.sort_by_key(|&(_, bytes)| Reverse(bytes));
    rows
}

fn top_level(tree: &Tree, dead: &[bool]) -> Vec<(String, Kind, u64)> {
    let mut rows: Vec<(String, Kind, u64)> = tree
        .node(ROOT)
        .children()
        .filter(|&c| !dead[c as usize] && tree.node(c).alloc() > 0)
        .map(|c| {
            let n = tree.node(c);
            (
                String::from_utf8_lossy(tree.name(c)).into_owned(),
                n.kind(),
                n.alloc(),
            )
        })
        .collect();
    rows.sort_by_key(|r| Reverse(r.2));
    rows.truncate(15);
    rows
}

const NO_EXT: [u8; 8] = [0; 8];
const LONG_EXT: [u8; 8] = [0xff; 8];

fn ext_key(name: &[u8]) -> [u8; 8] {
    let Some(dot) = name.iter().rposition(|&b| b == b'.') else {
        return NO_EXT;
    };
    let ext = &name[dot + 1..];
    if dot == 0 || ext.is_empty() {
        return NO_EXT;
    }
    if ext.len() > 7 {
        return LONG_EXT;
    }
    let mut key = [0u8; 8];
    for (slot, b) in key.iter_mut().zip(ext) {
        *slot = b.to_ascii_lowercase();
    }
    key
}

fn type_totals(tree: &Tree, dead: &[bool]) -> Vec<TypeTotal> {
    let mut by_ext: HashMap<[u8; 8], (u64, u64)> = HashMap::new();
    for (i, n) in tree.nodes().iter().enumerate().skip(1) {
        if n.kind() != Kind::File || n.alloc() == 0 || dead[i] {
            continue;
        }
        let slot = by_ext.entry(ext_key(tree.name(i as NodeId))).or_default();
        slot.0 += n.alloc();
        slot.1 += 1;
    }
    let mut rows: Vec<TypeTotal> = by_ext
        .into_iter()
        .map(|(key, (bytes, files))| {
            let ext = match key {
                NO_EXT => "(none)".to_string(),
                LONG_EXT => "(other)".to_string(),
                _ => String::from_utf8_lossy(&key)
                    .trim_end_matches('\0')
                    .to_string(),
            };
            let kind = match key {
                NO_EXT | LONG_EXT => filetype::OTHER,
                _ => filetype::classify(format!("x.{ext}").as_bytes()),
            };
            TypeTotal {
                ext,
                kind: TYPES[kind as usize],
                bytes,
                files,
            }
        })
        .collect();
    rows.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.ext.cmp(&b.ext)));
    rows.truncate(20);
    rows
}

fn age_days(tree: &Tree, id: NodeId, now: SystemTime) -> Option<u32> {
    let modified = std::fs::symlink_metadata(tree.os_path(id))
        .ok()?
        .modified()
        .ok()?;
    // A modified time in the future (clock changes) reads as brand new.
    let age = now.duration_since(modified).unwrap_or_default();
    Some(u32::try_from(age.as_secs() / 86_400).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redact(names: &[&str], text: &str) -> String {
        let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        Redactor::new(&names).apply(text).into_owned()
    }

    #[test]
    fn redacts_whole_segments_only() {
        assert_eq!(
            redact(&["me"], r"C:\Users\me\me.txt"),
            r"C:\Users\<user>\me.txt"
        );
        assert_eq!(redact(&["me"], "/home/me/memo"), "/home/<user>/memo");
        assert_eq!(
            redact(&["Me"], r"C:\Users\ME\Docs"),
            r"C:\Users\<user>\Docs"
        );
    }

    #[test]
    fn redacts_every_name_and_leaves_other_text_alone() {
        assert_eq!(redact(&["a1", "b2"], r"D:\a1\x\b2"), r"D:\<user>\x\<user>");
        assert_eq!(redact(&[], "anything"), "anything");
        assert_eq!(redact(&["me"], ""), "");
    }

    #[test]
    fn redacts_email_addresses_but_keeps_the_last_label() {
        let none: [&str; 0] = [];
        let r = |t: &str| redact(&none, t);
        assert_eq!(
            r(r"C:\Outlook\sam.sample@example.com.ost"),
            r"C:\Outlook\<email>.ost"
        );
        assert_eq!(r("Mail/bob+tag@example.co.uk.bak"), "Mail/<email>.bak");
        assert_eq!(r("write to bob@example.com."), "write to <email>.com.");
        // Not addresses: no local part, or no dot in the domain.
        assert_eq!(r("a @ b.c"), "a @ b.c");
        assert_eq!(r("x@localhost"), "x@localhost");
        assert_eq!(r("@b.c"), "@b.c");
        assert_eq!(r("no at sign"), "no at sign");
    }

    #[test]
    fn redacts_names_and_emails_together() {
        assert_eq!(
            redact(&["me"], r"C:\Users\me\Outlook\me@corp.example.ost"),
            r"C:\Users\<user>\Outlook\<email>.ost"
        );
    }

    #[test]
    fn extension_keys() {
        assert_eq!(ext_key(b"a.TXT"), *b"txt\0\0\0\0\0");
        assert_eq!(ext_key(b"README"), NO_EXT);
        assert_eq!(ext_key(b".gitignore"), NO_EXT);
        assert_eq!(ext_key(b"trailing."), NO_EXT);
        assert_eq!(ext_key(b"x.verylongext"), LONG_EXT);
    }
}
