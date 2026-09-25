//! What the UI shows of a scanned [`Tree`]: the nested treemap of one folder,
//! packed into a binary frame.
//!
//! [`layout`] calls [`squarify`] once per folder, breadth first. The view
//! folder's children fill the viewport, and each folder tile big enough to
//! show contents gets its own children laid out inside it, below a name
//! strip when there's room. It reads only the in-memory tree, so drilling
//! into a folder is a layout of a subtree, never a rescan.
//!
//! The work depends on the viewport, not on the size of the tree:
//! - children too small to see (under [`MIN_AREA`] square pixels) are merged
//!   into one [`TileKind::Rest`] tile per folder *before* sorting, so a
//!   folder holding 100 000 tiny files costs one linear pass over them;
//! - folders whose inside is under [`MIN_NEST`] pixels wide or tall stay closed;
//! - a layout never exceeds [`MAX_TILES`].
//!
//! Sizes are sizes on disk ([`qs_model::Node::alloc`]). Lengths are CSS pixels.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::time::Instant;

use qs_model::filetype::{self, TYPES, Totals, Visit};
use qs_model::{FLAG_SCANNING, Kind, NodeId, ROOT, Tree};
use qs_treemap::{Rect, squarify};

/// Gap between a folder tile's edges and its contents.
pub const PAD: f64 = 2.0;
/// Height of a folder's name strip. Only folder tiles at least
/// [`HEADER_MIN_W`] by [`HEADER_MIN_H`] get one; smaller ones get [`PAD`].
pub const HEADER: f64 = 16.0;
pub const HEADER_MIN_W: f64 = 64.0;
pub const HEADER_MIN_H: f64 = 44.0;
/// A folder's contents are laid out only if the space for them is at least
/// this wide and tall.
pub const MIN_NEST: f64 = 6.0;
/// Children that would get less area than this are merged into one tile.
pub const MIN_AREA: f64 = 16.0;
/// Upper bound on tiles per layout; deeper levels are dropped beyond it.
pub const MAX_TILES: usize = 250_000;

/// [`Tile::parent`] of the view folder's direct children.
pub const NO_PARENT: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TileKind {
    File = 0,
    Dir = 1,
    Link = 2,
    Other = 3,
    /// The children of [`Tile::node`] too small to draw one by one.
    Rest = 4,
}

#[derive(Clone, Copy, Debug)]
pub struct Tile {
    pub rect: Rect,
    /// Index of the enclosing folder's tile, or [`NO_PARENT`]. Always lower
    /// than this tile's own index, and the tiles sharing a parent are adjacent.
    pub parent: u32,
    /// The file or folder. For [`TileKind::Rest`], the folder whose children it merges.
    pub node: NodeId,
    pub kind: TileKind,
    /// 0 for the view folder's direct children.
    pub depth: u8,
    /// [`qs_model`] `FLAG_*` bits. A Rest tile has [`FLAG_SCANNING`] if any
    /// folder it merges does.
    pub flags: u8,
    /// The folder's contents are laid out below a name strip.
    pub header: bool,
    /// Size on disk.
    pub size: u64,
    /// Folders: items below, at all depths. Rest: children merged. Otherwise 0.
    pub items: u32,
    /// A [`filetype`] type: a file's own, a folder's main content (or
    /// [`filetype::MIXED`]), what a Rest tile's children mostly are. Folders
    /// and Rest tiles are [`filetype::NONE`] unless the layout had a
    /// [`TypeIndex`]; links and devices always are.
    pub ty: u8,
}

/// The type of every file and the main content of every folder in a finished
/// tree, so a layout can colour a folder tile it draws closed, or a tile that
/// merges small files, without reading what is inside.
///
/// One byte per node, built by one pass over the tree ([`filetype::fold`]).
/// It describes the tree as it was built: after a deletion, build a new one.
pub struct TypeIndex {
    of: Vec<u8>,
}

impl TypeIndex {
    pub fn build(tree: &Tree) -> TypeIndex {
        let mut of = vec![filetype::NONE; tree.len()];
        filetype::fold(tree, |visit| match visit {
            Visit::File(id, kind) => of[id as usize] = kind,
            Visit::Dir(id, totals) => of[id as usize] = filetype::dominant(totals),
        });
        TypeIndex { of }
    }

    /// The type of `id`: a file's own, or a folder's main content.
    pub fn of(&self, id: NodeId) -> u8 {
        self.of.get(id as usize).copied().unwrap_or(filetype::NONE)
    }
}

/// Where a folder tile's contents go: below the name strip if the tile is
/// big enough for one, otherwise inset by [`PAD`].
pub fn content_rect(r: Rect) -> (Rect, bool) {
    let header = r.w >= HEADER_MIN_W && r.h >= HEADER_MIN_H;
    let top = if header { HEADER } else { PAD };
    (
        Rect::new(r.x + PAD, r.y + top, r.w - 2.0 * PAD, r.h - top - PAD),
        header,
    )
}

/// Lays out the contents of `folder`, nested, in a `width` by `height`
/// viewport. Tiles come parents first (breadth first), and within one
/// folder largest first. An unknown folder or an empty viewport gives no tiles.
pub fn layout(
    tree: &Tree,
    folder: NodeId,
    width: f64,
    height: f64,
    max_depth: Option<u8>,
) -> Vec<Tile> {
    layout_with(tree, folder, width, height, max_depth, None)
}

/// [`layout`], with the folders' and merged tiles' types filled in from `types`.
pub fn layout_with(
    tree: &Tree,
    folder: NodeId,
    width: f64,
    height: f64,
    max_depth: Option<u8>,
    types: Option<&TypeIndex>,
) -> Vec<Tile> {
    layout_open(tree, folder, width, height, max_depth, types, &[])
}

/// [`layout_with`], with the folders in `open` drawn open whatever their depth.
///
/// `max_depth` counts levels of tiles from the view folder, so a folder at the
/// limit is drawn closed however large it gets, and zooming into it only makes
/// a bigger solid block. A folder in `open` (one the user zoomed into) is
/// opened anyway, and the levels inside it are counted from it: zooming into a
/// folder shows `max_depth` levels of what it holds. [`Tile::depth`] stays the
/// depth below the view folder.
pub fn layout_open(
    tree: &Tree,
    folder: NodeId,
    width: f64,
    height: f64,
    max_depth: Option<u8>,
    types: Option<&TypeIndex>,
    open: &[NodeId],
) -> Vec<Tile> {
    let mut tiles = Vec::new();
    if folder as usize >= tree.len() {
        return tiles;
    }
    let viewport = Rect::new(0.0, 0.0, width, height);
    // (parent tile, folder, its inside, depth and level of its children).
    // The level is what `max_depth` limits: the depth, restarted at 0 below
    // each folder in `open`.
    let mut queue = VecDeque::from([(NO_PARENT, folder, viewport, 0u8, 0u8)]);
    // (size, child); None stands for the merged small children.
    let mut items: Vec<(u64, Option<NodeId>)> = Vec::new();
    let min_area = match max_depth {
        Some(d) => {
            let inv = 10.0 - (d.clamp(1, 10) as f64);
            MIN_AREA + 20.0 * inv * inv
        }
        None => MIN_AREA,
    };

    while let Some((parent, dir, bounds, depth, level)) = queue.pop_front() {
        let d = tree.node(dir);
        // Children smaller than this would get under min_area pixels.
        let cutoff = d.alloc() as f64 * min_area / bounds.area();
        items.clear();
        let (mut rest_size, mut rest_count, mut rest_last, mut rest_flags) =
            (0u64, 0u32, ROOT, 0u8);
        let mut rest_types: Totals = [0; TYPES.len()];
        for c in d.children() {
            let n = tree.node(c);
            let size = n.alloc();
            if size == 0 {
                continue;
            }
            if (size as f64) < cutoff {
                rest_size += size;
                rest_count += 1;
                rest_last = c;
                rest_flags |= n.flags() & FLAG_SCANNING;
                if let Some(types) = types {
                    let ty = types.of(c);
                    if let Some(slot) = rest_types.get_mut(ty as usize) {
                        *slot += size;
                    }
                }
            } else {
                items.push((size, Some(c)));
            }
        }
        match rest_count {
            0 => {}
            1 => items.push((rest_size, Some(rest_last))),
            _ => items.push((rest_size, None)),
        }

        let placed = squarify(items.iter().map(|&(size, _)| size), bounds);
        if tiles.len() + placed.len() > MAX_TILES {
            break;
        }
        for t in placed {
            let (size, child) = items[t.index];
            let mut tile = Tile {
                rect: t.rect,
                parent,
                node: dir,
                kind: TileKind::Rest,
                depth,
                flags: rest_flags,
                header: false,
                size,
                items: rest_count,
                ty: if types.is_some() {
                    filetype::dominant(&rest_types)
                } else {
                    filetype::NONE
                },
            };
            if let Some(c) = child {
                let n = tree.node(c);
                tile.node = c;
                tile.flags = n.flags();
                tile.kind = match n.kind() {
                    Kind::File => TileKind::File,
                    Kind::Dir => TileKind::Dir,
                    Kind::Link => TileKind::Link,
                    Kind::Other => TileKind::Other,
                };
                tile.items = if n.kind() == Kind::Dir { n.items() } else { 0 };
                tile.ty = match (n.kind(), types) {
                    (Kind::File, Some(types)) => types.of(c),
                    (Kind::File, None) => filetype::classify(tree.name(c)),
                    (Kind::Dir, Some(types)) => types.of(c),
                    _ => filetype::NONE,
                };
                if n.kind() == Kind::Dir && !n.children().is_empty() {
                    let (inner, header) = content_rect(t.rect);
                    let next_depth = depth.saturating_add(1);
                    let forced = open.contains(&c);
                    let next_level = if forced { 0 } else { level.saturating_add(1) };
                    let over_depth = !forced && max_depth.is_some_and(|m| next_level >= m);
                    if inner.w >= MIN_NEST && inner.h >= MIN_NEST && !over_depth {
                        tile.header = header;
                        let index = tiles.len() as u32;
                        queue.push_back((index, c, inner, next_depth, next_level));
                    }
                }
            }
            tiles.push(tile);
        }
    }
    tiles
}

/// What to lay out: a folder and the viewport size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub folder: NodeId,
    pub width: f64,
    pub height: f64,
    pub max_depth: Option<u8>,
}

/// Lays out `view` and encodes it with [`encode`], timing the layout.
pub fn frame(tree: &Tree, view: View, extra: &str) -> Vec<u8> {
    frame_with(tree, view, None, extra)
}

/// [`frame`], with folder and merged-tile types from `types` (see [`layout_with`]).
pub fn frame_with(tree: &Tree, view: View, types: Option<&TypeIndex>, extra: &str) -> Vec<u8> {
    frame_open(tree, view, types, &[], extra)
}

/// [`frame_with`], with the folders in `open` drawn open (see [`layout_open`]).
pub fn frame_open(
    tree: &Tree,
    view: View,
    types: Option<&TypeIndex>,
    open: &[NodeId],
    extra: &str,
) -> Vec<u8> {
    let start = Instant::now();
    let tiles = layout_open(
        tree,
        view.folder,
        view.width,
        view.height,
        view.max_depth,
        types,
        open,
    );
    let micros = start.elapsed().as_micros() as u64;
    encode(tree, view, &tiles, micros, extra)
}

/// Layout passes [`fit`] makes at most.
const FIT_PASSES: usize = 4;
/// [`fit`] settles once the tile fills at least this much of the room inside the margin.
const FIT_MIN_FILL: f64 = 0.9;
/// What a pass that missed aims for, a little under a full fit, so the next lands in range.
const FIT_AIM: f64 = 0.95;

/// What to fit: one folder's tile, in a window.
pub struct FitSpec<'a> {
    /// The folder the layout is of, and the window at 1x: its width and height.
    pub view: View,
    pub types: Option<&'a TypeIndex>,
    /// Folders drawn open, which must include `node` if it is at the depth limit.
    pub open: &'a [NodeId],
    /// The folder whose tile should fill the window.
    pub node: NodeId,
    /// Space to leave free on every side, in pixels.
    pub margin: f64,
    /// A first guess at the zoom.
    pub from_zoom: f64,
    pub max_zoom: f64,
}

/// A layout of `spec.view.folder` at the zoom where a folder's tile fills the window.
pub struct Fit {
    /// The layout is `zoom` times the window's size.
    pub zoom: f64,
    /// The tile of `spec.node` in that layout, in the same pixels.
    pub rect: Rect,
    pub tiles: Vec<Tile>,
    /// Layout time over all passes.
    pub layout_us: u64,
}

/// Finds the zoom at which the tile of `spec.node` fills the window (inside
/// the margin), and the layout at that zoom.
///
/// The tile can't be worked out from a smaller layout: padding and name
/// strips are fixed pixels, and which files are too small to draw depends on
/// the size, so a folder comes out somewhere else, and a different shape, at
/// another zoom. So this lays out at a guess, measures where the tile really
/// is, corrects the zoom, and repeats until it is close. Settles at
/// [`FIT_MIN_FILL`] to a full fit; at `max_zoom` it can be smaller than that.
/// `None` if the folder has no tile.
pub fn fit(tree: &Tree, spec: &FitSpec) -> Option<Fit> {
    let View {
        folder,
        width,
        height,
        max_depth,
    } = spec.view;
    let max_zoom = spec.max_zoom.max(1.0);
    let room_w = (width - 2.0 * spec.margin).max(1.0);
    let room_h = (height - 2.0 * spec.margin).max(1.0);
    let mut zoom = spec.from_zoom.clamp(1.0, max_zoom);
    let start = Instant::now();
    let mut best = None;
    for pass in 0..FIT_PASSES {
        let tiles = layout_open(
            tree,
            folder,
            width * zoom,
            height * zoom,
            max_depth,
            spec.types,
            spec.open,
        );
        // A pass that lost the tile (the layout hit its size limit) keeps the last one that had it.
        let Some(tile) = tiles
            .iter()
            .find(|t| t.node == spec.node && t.kind == TileKind::Dir)
        else {
            break;
        };
        let rect = tile.rect;
        let fill = (rect.w / room_w).max(rect.h / room_h);
        let next = (zoom * FIT_AIM / fill).clamp(1.0, max_zoom);
        let settled = (FIT_MIN_FILL..=1.0).contains(&fill);
        best = Some((zoom, rect, tiles));
        if settled || pass + 1 == FIT_PASSES || (next - zoom).abs() < 1e-3 * zoom {
            break;
        }
        zoom = next;
    }
    let (zoom, rect, tiles) = best?;
    Some(Fit {
        zoom,
        rect,
        tiles,
        layout_us: start.elapsed().as_micros() as u64,
    })
}

/// [`fit`], encoded as a frame of the layout at the fitted zoom. Its header
/// gains `focus`: the `zoom`, and the tile's `x`, `y`, `w` and `h` in the
/// frame's pixels.
pub fn fit_frame(tree: &Tree, spec: &FitSpec) -> Option<Vec<u8>> {
    let fit = fit(tree, spec)?;
    let mut extra = String::from("\"focus\":{\"zoom\":");
    json_num(&mut extra, fit.zoom);
    let Rect { x, y, w, h } = fit.rect;
    for (key, v) in [("x", x), ("y", y), ("w", w), ("h", h)] {
        let _ = write!(extra, ",\"{key}\":");
        json_num(&mut extra, v);
    }
    extra.push('}');
    let view = View {
        width: spec.view.width * fit.zoom,
        height: spec.view.height * fit.zoom,
        ..spec.view
    };
    Some(encode(tree, view, &fit.tiles, fit.layout_us, &extra))
}

/// Frame magic, "QSV2".
pub const MAGIC: [u8; 4] = *b"QSV2";

/// Packs a layout into one buffer that JavaScript reads with typed-array
/// views, without copying or parsing per tile. Little-endian throughout:
///
/// | Field     | Type               | Contents |
/// |-----------|--------------------|----------|
/// | magic     | 4 bytes            | [`MAGIC`] |
/// | json_len  | u32                | byte length of the header |
/// | header    | UTF-8 JSON         | see below |
/// | rects     | f32 × 4n           | x, y, w, h per tile |
/// | parent    | u32 × n            | [`Tile::parent`] |
/// | node      | u32 × n            | [`Tile::node`] |
/// | items     | u32 × n            | [`Tile::items`] |
/// | meta      | u32 × n            | kind \| depth << 8 \| flags << 16 \| header << 24 |
/// | size      | f64 × n            | [`Tile::size`] (exact below 2^53 bytes) |
/// | name_end  | u32 × n            | end of each tile's name in `names` (Rest tiles have none) |
/// | names     | bytes              | names, concatenated; WTF-8 on Windows |
/// | type      | u8 × n             | [`Tile::ty`], an index into the header's `types` (255: none) |
///
/// Every field after `json_len` starts on a multiple of 8 bytes; the gaps are
/// zeros. The header is an object with `folder`, `width`, `height`, `tiles`
/// (n), `names` (bytes), `layout_us`, `size`, `items` and `flags` of the folder,
/// `path` (its full path), `sep` (the path separator), `types` (the type ids
/// that [`Tile::ty`] indexes, [`filetype::TYPES`]) and `crumbs` (`[node, name]`
/// pairs from the scan root down to the folder), followed by the members in `extra`, which must be empty or valid JSON members
/// (e.g. `"scan":{...}`).
pub fn encode(tree: &Tree, view: View, tiles: &[Tile], layout_us: u64, extra: &str) -> Vec<u8> {
    let mut names = Vec::new();
    let mut name_end = Vec::with_capacity(tiles.len());
    for t in tiles {
        if t.kind != TileKind::Rest {
            names.extend_from_slice(tree.name(t.node));
        }
        name_end.push(names.len() as u32);
    }

    let mut header = String::with_capacity(256 + extra.len());
    let known = (view.folder as usize) < tree.len();
    let _ = write!(header, "{{\"folder\":{},\"width\":", view.folder);
    json_num(&mut header, view.width);
    header.push_str(",\"height\":");
    json_num(&mut header, view.height);
    let (size, items, flags) = if known {
        let n = tree.node(view.folder);
        (n.alloc(), n.items(), n.flags())
    } else {
        (0, 0, 0)
    };
    let _ = write!(
        header,
        ",\"tiles\":{},\"names\":{},\"layout_us\":{layout_us},\"size\":{size},\"items\":{items},\"flags\":{flags},\"sep\":",
        tiles.len(),
        names.len()
    );
    json_str(&mut header, std::path::MAIN_SEPARATOR_STR);
    header.push_str(",\"path\":");
    let mut crumbs = Vec::new();
    if known {
        json_str(&mut header, &tree.path_lossy(view.folder));
        let mut id = Some(view.folder);
        while let Some(n) = id {
            crumbs.push(n);
            id = tree.parent(n);
        }
    } else {
        header.push_str("\"\"");
    }
    header.push_str(",\"types\":[");
    for (i, ty) in TYPES.iter().enumerate() {
        if i > 0 {
            header.push(',');
        }
        json_str(&mut header, ty);
    }
    header.push_str("],\"crumbs\":[");
    for (i, &id) in crumbs.iter().rev().enumerate() {
        if i > 0 {
            header.push(',');
        }
        let _ = write!(header, "[{id},");
        json_str(&mut header, &String::from_utf8_lossy(tree.name(id)));
        header.push(']');
    }
    header.push(']');
    if !extra.is_empty() {
        header.push(',');
        header.push_str(extra);
    }
    header.push('}');

    let n = tiles.len();
    let mut out = Vec::with_capacity(16 + header.len() + n * 45 + names.len() + 64);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(header.as_bytes());
    pad8(&mut out);
    for t in tiles {
        for v in [t.rect.x, t.rect.y, t.rect.w, t.rect.h] {
            out.extend_from_slice(&(v as f32).to_le_bytes());
        }
    }
    pad8(&mut out);
    let columns: [&dyn Fn(&Tile) -> u32; 4] = [&|t| t.parent, &|t| t.node, &|t| t.items, &|t| {
        t.kind as u32 | (t.depth as u32) << 8 | (t.flags as u32) << 16 | (t.header as u32) << 24
    }];
    for column in columns {
        for t in tiles {
            out.extend_from_slice(&column(t).to_le_bytes());
        }
        pad8(&mut out);
    }
    for t in tiles {
        out.extend_from_slice(&(t.size as f64).to_le_bytes());
    }
    for end in name_end {
        out.extend_from_slice(&end.to_le_bytes());
    }
    pad8(&mut out);
    out.extend_from_slice(&names);
    pad8(&mut out);
    out.extend(tiles.iter().map(|t| t.ty));
    pad8(&mut out);
    out
}

fn pad8(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(8), 0);
}

/// Appends `s` as a JSON string literal.
pub fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_num(out: &mut String, v: f64) {
    if v.is_finite() {
        let _ = write!(out, "{v}");
    } else {
        out.push('0');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qs_model::NewEntry;

    enum Spec {
        File(String, u64),
        Dir(String, Vec<Spec>),
    }

    fn file(name: &str, size: u64) -> Spec {
        Spec::File(name.into(), size)
    }

    fn dir(name: &str, children: Vec<Spec>) -> Spec {
        Spec::Dir(name.into(), children)
    }

    /// Builds a tree the way the walker does: each folder's children in one
    /// contiguous block, numbered after it.
    fn build(children: Vec<Spec>) -> Tree {
        let mut tree = Tree::new(br"C:\data");
        let mut next = ROOT + 1;
        let mut queue = VecDeque::from([(ROOT, children)]);
        while let Some((parent, kids)) = queue.pop_front() {
            let first = next;
            next += kids.len() as u32;
            let (mut entries, mut names) = (Vec::new(), Vec::new());
            for kid in &kids {
                let (name, kind, size) = match kid {
                    Spec::File(name, size) => (name, Kind::File, *size),
                    Spec::Dir(name, _) => (name, Kind::Dir, 0),
                };
                entries.push(NewEntry {
                    name_off: names.len() as u32,
                    name_len: name.len() as u16,
                    kind,
                    flags: 0,
                    size,
                    alloc: size,
                });
                names.extend_from_slice(name.as_bytes());
            }
            tree.attach_children(parent, first, &entries, &names);
            for (i, kid) in kids.into_iter().enumerate() {
                if let Spec::Dir(_, sub) = kid {
                    queue.push_back((first + i as u32, sub));
                }
            }
        }
        tree.validate().unwrap();
        tree
    }

    /// root: big/{a/{x, y}, z}, photos/{p0..p29}, notes.txt
    fn sample() -> Tree {
        build(vec![
            dir(
                "big",
                vec![
                    dir("a", vec![file("x", 300_000), file("y", 100_000)]),
                    file("z", 200_000),
                ],
            ),
            dir(
                "photos",
                (0..30)
                    .map(|i| file(&format!("p{i}.jpg"), 10_000 + i * 997))
                    .collect(),
            ),
            file("notes.txt", 50_000),
        ])
    }

    fn find(tree: &Tree, path: &[&str]) -> NodeId {
        path.iter().fold(ROOT, |id, name| {
            tree.node(id)
                .children()
                .find(|&c| tree.name(c) == name.as_bytes())
                .unwrap()
        })
    }

    fn inside(inner: Rect, outer: Rect) -> bool {
        let tol = 1e-6;
        inner.x >= outer.x - tol
            && inner.y >= outer.y - tol
            && inner.x + inner.w <= outer.x + outer.w + tol
            && inner.y + inner.h <= outer.y + outer.h + tol
    }

    #[test]
    fn direct_children_fill_the_viewport_in_proportion() {
        let tree = sample();
        let tiles = layout(&tree, ROOT, 600.0, 400.0, None);
        let top: Vec<&Tile> = tiles.iter().filter(|t| t.parent == NO_PARENT).collect();
        assert_eq!(top.len(), 3);
        let total = tree.node(ROOT).alloc() as f64;
        let area: f64 = top.iter().map(|t| t.rect.area()).sum();
        assert!((area - 240_000.0).abs() < 1e-6);
        for t in top {
            assert_eq!(t.size, tree.node(t.node).alloc());
            assert!((t.rect.area() - 240_000.0 * t.size as f64 / total).abs() < 1e-6);
            assert_eq!(t.depth, 0);
        }
    }

    #[test]
    fn nested_tiles_sit_inside_their_folder_and_siblings_are_adjacent() {
        let tree = sample();
        let tiles = layout(&tree, ROOT, 900.0, 700.0, None);
        assert!(tiles.iter().any(|t| t.depth == 2), "expected 3 levels");
        let mut seen_parents = Vec::new();
        for (i, t) in tiles.iter().enumerate() {
            if t.parent != NO_PARENT {
                let p = &tiles[t.parent as usize];
                assert!((t.parent as usize) < i);
                assert_eq!(p.kind, TileKind::Dir);
                assert_eq!(tree.parent(t.node), Some(p.node));
                assert_eq!(t.depth, p.depth + 1);
                assert!(
                    inside(t.rect, content_rect(p.rect).0),
                    "{t:?} outside {p:?}"
                );
            }
            if seen_parents.last() != Some(&t.parent) {
                assert!(
                    !seen_parents.contains(&t.parent),
                    "siblings of {i} split up"
                );
                seen_parents.push(t.parent);
            }
        }
        let big = tiles
            .iter()
            .find(|t| t.node == find(&tree, &["big"]))
            .unwrap();
        assert!(big.header, "a large folder gets a name strip");
    }

    #[test]
    fn a_subfolder_layout_only_contains_that_subtree() {
        let tree = sample();
        let big = find(&tree, &["big"]);
        let tiles = layout(&tree, big, 400.0, 300.0, None);
        assert_eq!(tiles.len(), 4, "a, z, and a's x and y");
        for t in &tiles {
            let mut id = t.node;
            while id != big {
                id = tree.parent(id).expect("tile outside the folder");
            }
        }
        let area: f64 = tiles
            .iter()
            .filter(|t| t.parent == NO_PARENT)
            .map(|t| t.rect.area())
            .sum();
        assert!((area - 120_000.0).abs() < 1e-6);
    }

    #[test]
    fn tiny_children_merge_into_one_rest_tile() {
        let mut kids: Vec<Spec> = (0..100_000).map(|i| file(&format!("f{i}"), 4096)).collect();
        kids.push(file("huge.iso", 1 << 40));
        let tree = build(vec![dir("cache", kids)]);
        let cache = find(&tree, &["cache"]);

        let tiles = layout(&tree, cache, 1920.0, 1080.0, None);
        assert_eq!(tiles.len(), 2, "{tiles:?}");
        let rest = tiles.iter().find(|t| t.kind == TileKind::Rest).unwrap();
        assert_eq!(
            (rest.node, rest.items, rest.size),
            (cache, 100_000, 100_000 * 4096)
        );

        // A single small child keeps its own tile.
        let tree = build(vec![file("big", 1 << 40), file("small", 1)]);
        let tiles = layout(&tree, ROOT, 100.0, 100.0, None);
        assert!(tiles.iter().all(|t| t.kind == TileKind::File), "{tiles:?}");
        assert_eq!(tiles.len(), 2);
    }

    #[test]
    fn folders_still_scanning_are_marked_even_when_merged() {
        let mut tree = build(vec![
            file("huge.iso", 1 << 40),
            dir("a", vec![file("x", 4096)]),
            dir("b", vec![file("y", 4096)]),
        ]);
        let b = find(&tree, &["b"]);
        tree.set_flags(ROOT, FLAG_SCANNING);
        tree.set_flags(b, FLAG_SCANNING);
        tree.validate().unwrap();
        let view = View {
            folder: ROOT,
            width: 100.0,
            height: 100.0,
            max_depth: None,
        };

        let tiles = layout(&tree, ROOT, view.width, view.height, view.max_depth);
        assert_eq!(tiles.len(), 2, "{tiles:?}");
        let rest = tiles.iter().find(|t| t.kind == TileKind::Rest).unwrap();
        assert_eq!(rest.flags & FLAG_SCANNING, FLAG_SCANNING);
        let huge = tiles.iter().find(|t| t.kind == TileKind::File).unwrap();
        assert_eq!(huge.flags, 0);
        let bytes = frame(&tree, view, "");
        assert!(split_header(&bytes).0.contains(r#""flags":8,"#));

        tree.clear_flags(b, FLAG_SCANNING);
        tree.clear_flags(ROOT, FLAG_SCANNING);
        let tiles = layout(&tree, ROOT, view.width, view.height, view.max_depth);
        assert!(tiles.iter().all(|t| t.flags == 0), "{tiles:?}");
        let bytes = frame(&tree, view, "");
        assert!(split_header(&bytes).0.contains(r#""flags":0,"#));
    }

    #[test]
    fn unusable_views_give_no_tiles() {
        let tree = sample();
        for (folder, w, h) in [
            (ROOT, 0.0, 100.0),
            (ROOT, 100.0, f64::NAN),
            (ROOT, f64::INFINITY, 100.0),
            (tree.len() as u32, 100.0, 100.0),
            (find(&tree, &["notes.txt"]), 100.0, 100.0),
        ] {
            assert!(
                layout(&tree, folder, w, h, None).is_empty(),
                "{folder} {w}x{h}"
            );
            let view = View {
                folder,
                width: w,
                height: h,
                max_depth: None,
            };
            let bytes = frame(&tree, view, "");
            let (header, _) = split_header(&bytes);
            assert!(
                !header.contains("NaN") && !header.contains("inf"),
                "{header}"
            );
        }
    }

    fn split_header(bytes: &[u8]) -> (&str, usize) {
        assert_eq!(bytes[..4], MAGIC);
        let len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let header = std::str::from_utf8(&bytes[8..8 + len]).unwrap();
        (header, (8 + len).next_multiple_of(8))
    }

    #[test]
    fn frames_decode_back_to_the_tiles() {
        let tree = sample();
        let a = find(&tree, &["big", "a"]);
        let view = View {
            folder: ROOT,
            width: 800.0,
            height: 500.0,
            max_depth: None,
        };
        let tiles = layout(&tree, view.folder, view.width, view.height, view.max_depth);
        let bytes = encode(&tree, view, &tiles, 42, "\"scan\":{\"done\":true}");
        assert_eq!(bytes.len() % 8, 0);

        let (header, mut off) = split_header(&bytes);
        let n = tiles.len();
        assert!(header.starts_with(&format!(
            "{{\"folder\":0,\"width\":800,\"height\":500,\"tiles\":{n},"
        )));
        assert!(header.contains(r#""sep":"#) && header.contains(r#""crumbs":[[0,"C:\\data"]]"#));
        assert!(header.ends_with(r#","scan":{"done":true}}"#), "{header}");

        let mut take = |bytes_per_tile: usize| {
            let start = off;
            off = (off + n * bytes_per_tile).next_multiple_of(8);
            start
        };
        let (rects, parent, node, _items, meta, size, name_end) = (
            take(16),
            take(4),
            take(4),
            take(4),
            take(4),
            take(8),
            take(4),
        );
        let u32_at = |base: usize, i: usize| {
            u32::from_le_bytes(bytes[base + 4 * i..base + 4 * i + 4].try_into().unwrap())
        };
        let names_start = off;
        let mut prev_end = 0;
        for (i, t) in tiles.iter().enumerate() {
            let x = f32::from_le_bytes(
                bytes[rects + 16 * i..rects + 16 * i + 4]
                    .try_into()
                    .unwrap(),
            );
            assert_eq!(x, t.rect.x as f32);
            assert_eq!(u32_at(parent, i), t.parent);
            assert_eq!(u32_at(node, i), t.node);
            assert_eq!(u32_at(meta, i) & 0xff, t.kind as u32);
            assert_eq!((u32_at(meta, i) >> 8) & 0xff, t.depth as u32);
            let s = f64::from_le_bytes(bytes[size + 8 * i..size + 8 * i + 8].try_into().unwrap());
            assert_eq!(s, t.size as f64);
            let end = u32_at(name_end, i) as usize;
            let name = &bytes[names_start + prev_end..names_start + end];
            assert_eq!(name, tree.name(t.node));
            prev_end = end;
        }
        let types_start = (names_start + prev_end).next_multiple_of(8);
        assert_eq!(types_start + n.next_multiple_of(8), bytes.len());
        for (i, t) in tiles.iter().enumerate() {
            assert_eq!(bytes[types_start + i], t.ty);
        }

        // Crumbs run from the scan root down to the folder.
        let bytes = frame(&tree, View { folder: a, ..view }, "");
        let (header, _) = split_header(&bytes);
        let big = find(&tree, &["big"]);
        assert!(
            header.contains(&format!(
                r#""crumbs":[[0,"C:\\data"],[{big},"big"],[{a},"a"]]"#
            )),
            "{header}"
        );
    }

    fn ty_of(tree: &Tree, tiles: &[Tile], name: &str) -> u8 {
        tiles
            .iter()
            .find(|t| t.kind != TileKind::Rest && tree.name(t.node) == name.as_bytes())
            .unwrap_or_else(|| panic!("no tile named {name}"))
            .ty
    }

    fn type_id(name: &str) -> u8 {
        TYPES.iter().position(|t| *t == name).unwrap() as u8
    }

    #[test]
    fn tiles_carry_their_type() {
        let tree = sample();
        let types = TypeIndex::build(&tree);
        let tiles = layout_with(&tree, ROOT, 900.0, 700.0, None, Some(&types));
        assert_eq!(ty_of(&tree, &tiles, "p3.jpg"), type_id("image"));
        assert_eq!(ty_of(&tree, &tiles, "notes.txt"), type_id("code"));
        assert_eq!(
            ty_of(&tree, &tiles, "photos"),
            type_id("image"),
            "a folder is what it mostly holds"
        );
        assert_eq!(
            ty_of(&tree, &tiles, "big"),
            filetype::OTHER,
            "extensionless files are unrecognised"
        );

        // Without an index files still know their type; folders don't.
        let plain = layout(&tree, ROOT, 900.0, 700.0, None);
        assert_eq!(ty_of(&tree, &plain, "p3.jpg"), type_id("image"));
        assert_eq!(ty_of(&tree, &plain, "photos"), filetype::NONE);
    }

    #[test]
    fn merged_tiles_take_the_type_of_what_they_merge() {
        let mut kids: Vec<Spec> = (0..1000)
            .map(|i| file(&format!("f{i}.log"), 4096))
            .collect();
        kids.push(file("huge.iso", 1 << 40));
        let tree = build(vec![dir("cache", kids)]);
        let cache = find(&tree, &["cache"]);
        let types = TypeIndex::build(&tree);

        let rest_ty = |types: Option<&TypeIndex>| {
            let tiles = layout_with(&tree, cache, 1920.0, 1080.0, None, types);
            tiles.iter().find(|t| t.kind == TileKind::Rest).unwrap().ty
        };
        assert_eq!(rest_ty(Some(&types)), type_id("temp"));
        assert_eq!(rest_ty(None), filetype::NONE);
    }

    #[test]
    fn frame_headers_name_the_types() {
        let tree = sample();
        let view = View {
            folder: ROOT,
            width: 100.0,
            height: 100.0,
            max_depth: None,
        };
        let bytes = frame(&tree, view, "");
        let (header, _) = split_header(&bytes);
        assert!(
            header.contains(r#""types":["video","image","audio","#),
            "{header}"
        );
        assert!(header.contains(r#""other","mixed"],"crumbs""#), "{header}");
    }

    #[test]
    fn json_strings_are_escaped() {
        let mut s = String::new();
        json_str(&mut s, "a\"b\\c\n</script>日本");
        assert_eq!(s, r#""a\"b\\c\u000a</script>日本""#);
    }

    /// a/b/c/d/e/f/{x, y}: six folders deep, one chain.
    fn chain() -> Tree {
        let mut inner = vec![file("x", 600_000), file("y", 400_000)];
        for name in ["f", "e", "d", "c", "b", "a"] {
            inner = vec![dir(name, inner)];
        }
        build(inner)
    }

    fn has_child_tiles(tree: &Tree, tiles: &[Tile], folder: NodeId) -> bool {
        tiles.iter().any(|t| tree.parent(t.node) == Some(folder))
    }

    #[test]
    fn a_folder_at_the_depth_limit_stays_closed_unless_it_is_open() {
        let tree = chain();
        let [c, f] =
            [&["a", "b", "c"][..], &["a", "b", "c", "d", "e", "f"][..]].map(|p| find(&tree, p));
        let x = find(&tree, &["a", "b", "c", "d", "e", "f", "x"]);

        // Levels 0, 1 and 2 are a, b and c; c's contents are the fourth level.
        let closed = layout_open(&tree, ROOT, 900.0, 700.0, Some(3), None, &[]);
        assert!(!has_child_tiles(&tree, &closed, c), "{closed:?}");

        // Open, c shows three levels of its own (d, e, f), so f is the closed one.
        let opened = layout_open(&tree, ROOT, 900.0, 700.0, Some(3), None, &[c]);
        assert!(has_child_tiles(&tree, &opened, c));
        assert!(has_child_tiles(&tree, &opened, tree.parent(f).unwrap()));
        assert!(
            !has_child_tiles(&tree, &opened, f),
            "counted from c, f is at the limit"
        );
        assert!(!opened.iter().any(|t| t.node == x));

        // Opening f as well shows what it holds. Tile depth stays the depth below the view.
        let both = layout_open(&tree, ROOT, 900.0, 700.0, Some(3), None, &[c, f]);
        let tile = both.iter().find(|t| t.node == x).expect("x is drawn");
        assert_eq!(tile.depth, 6);
    }

    #[test]
    fn opening_a_folder_leaves_the_rest_of_the_layout_alone() {
        let tree = sample();
        let big = find(&tree, &["big"]);
        let plain = layout(&tree, ROOT, 900.0, 700.0, Some(3));
        let open = layout_open(&tree, ROOT, 900.0, 700.0, Some(3), None, &[big]);
        assert_eq!(plain.len(), open.len());
        for (p, o) in plain.iter().zip(&open) {
            assert_eq!((p.node, p.kind, p.depth), (o.node, o.kind, o.depth));
            assert_eq!((p.rect.x, p.rect.w), (o.rect.x, o.rect.w));
        }
    }

    /// 6 folders of 5 of 6 of 25 files of pseudo-random sizes.
    fn wide() -> Tree {
        let mut seed = 12345u64;
        let mut size = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % 90_000 + 1_000
        };
        let top = (0..6)
            .map(|a| {
                let mid = (0..5)
                    .map(|b| {
                        let low = (0..6)
                            .map(|c| {
                                let files = (0..25)
                                    .map(|f| file(&format!("f{f}"), size() * (c + 1)))
                                    .collect();
                                dir(&format!("c{c}"), files)
                            })
                            .collect();
                        dir(&format!("b{b}"), low)
                    })
                    .collect();
                dir(&format!("a{a}"), mid)
            })
            .collect();
        build(top)
    }

    fn spec<'a>(tree: &Tree, path: &[&str], open: &'a [NodeId], from_zoom: f64) -> FitSpec<'a> {
        FitSpec {
            view: View {
                folder: ROOT,
                width: 1400.0,
                height: 800.0,
                max_depth: Some(3),
            },
            types: None,
            open,
            node: find(tree, path),
            margin: 24.0,
            from_zoom,
            max_zoom: 8.0,
        }
    }

    #[test]
    fn a_folder_moves_and_changes_shape_when_the_layout_is_resized() {
        // Why `fit` measures instead of scaling: the guess from the 1x layout misses.
        let tree = wide();
        let id = find(&tree, &["a2", "b3"]);
        let at = |k: f64| {
            let tiles = layout(&tree, ROOT, 1400.0 * k, 800.0 * k, Some(3));
            tiles.iter().find(|t| t.node == id).unwrap().rect
        };
        let (one, two) = (at(1.0), at(2.0));
        let guessed = (one.w * 2.0, one.h * 2.0);
        assert!(
            (two.w - guessed.0).abs() > 20.0 || (two.h - guessed.1).abs() > 20.0,
            "{one:?} {two:?}"
        );
    }

    #[test]
    fn fit_lands_the_folder_inside_the_window_whatever_the_guess() {
        let tree = wide();
        for path in [&["a2"][..], &["a2", "b3"][..], &["a5", "b0", "c4"][..]] {
            let node = find(&tree, path);
            for guess in [1.0, 2.7, 8.0] {
                let open = [node];
                let s = spec(&tree, path, &open, guess);
                let fit = fit(&tree, &s).expect("the folder has a tile");
                let (room_w, room_h) = (1400.0 - 48.0, 800.0 - 48.0);
                let fill = (fit.rect.w / room_w).max(fit.rect.h / room_h);
                assert!(
                    fit.zoom >= 1.0 && fit.zoom <= 8.0,
                    "{path:?} {guess}: {}",
                    fit.zoom
                );
                // At the zoom limit a small folder can't fill the window; otherwise it does.
                if fit.zoom < 8.0 {
                    assert!(
                        (0.85..=1.05).contains(&fill),
                        "{path:?} from {guess}: fill {fill}"
                    );
                } else {
                    assert!(fill <= 1.05, "{path:?} from {guess}: fill {fill}");
                }
                // The rectangle is the tile of the returned layout, not of an earlier pass.
                let tile = fit
                    .tiles
                    .iter()
                    .find(|t| t.node == node && t.kind == TileKind::Dir);
                assert_eq!(tile.unwrap().rect.x, fit.rect.x);
            }
        }
    }

    #[test]
    fn fit_frames_name_the_tile_and_the_layout_size() {
        let tree = wide();
        let node = find(&tree, &["a2", "b3", "c4"]);
        let open = [node];
        let s = spec(&tree, &["a2", "b3", "c4"], &open, 3.0);
        let fit = fit(&tree, &s).unwrap();
        let bytes = fit_frame(&tree, &s).unwrap();
        let (header, _) = split_header(&bytes);
        assert!(
            header.contains(&format!("\"width\":{}", 1400.0 * fit.zoom)),
            "{header}"
        );
        assert!(header.contains("\"focus\":{\"zoom\":"), "{header}");
        assert!(
            header.contains(&format!("\"x\":{}", fit.rect.x)),
            "{header}"
        );
        assert!(header.ends_with("}}"), "{header}");

        // A folder that isn't in the layout has no fit.
        let missing = FitSpec {
            node: tree.len() as u32,
            ..spec(&tree, &["a2"], &[], 1.0)
        };
        assert!(fit_frame(&tree, &missing).is_none());
    }
}
