//! Squarified treemap layout, after Bruls, Huizing and van Wijk,
//! *Squarified Treemaps*.
//!
//! [`squarify`] divides a rectangle among a list of sized items, keeping the
//! pieces close to square. It knows nothing about files: items are plain
//! sizes, and each output [`Tile`] points back at its item by position in the
//! input. A nested treemap is one call per level, using a tile as the bounds
//! of the next call.
//!
//! ```
//! use qs_treemap::{Rect, squarify};
//!
//! let items = [("a", 6), ("b", 6), ("c", 4), ("d", 3), ("e", 2), ("f", 2), ("g", 1)];
//! let bounds = Rect::new(0.0, 0.0, 6.0, 4.0);
//! let tiles = squarify(items.iter().map(|&(_, size)| size), bounds);
//!
//! assert_eq!(tiles.len(), items.len());
//! for tile in &tiles {
//!     let (_name, size) = items[tile.index];
//!     // The sizes add up to the bounds' area here, so each area equals its size.
//!     assert!((tile.rect.area() - size as f64).abs() < 1e-9);
//! }
//! ```

use std::cmp::Reverse;

/// An axis-aligned rectangle. In screen coordinates (y down), `(x, y)` is the
/// top-left corner.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    #[inline]
    pub fn area(&self) -> f64 {
        self.w * self.h
    }

    /// Longer side over shorter side: 1 for a square, infinite if exactly one
    /// side is 0.
    #[inline]
    pub fn aspect_ratio(&self) -> f64 {
        self.w.max(self.h) / self.w.min(self.h)
    }
}

/// One item's place in a layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    /// Position of the item in the sequence passed to [`squarify`].
    pub index: usize,
    pub rect: Rect,
}

/// Lays out items with the given sizes inside `bounds`, giving each an area
/// proportional to its size.
///
/// - Items are placed largest first, in rows. Each row lies along the shorter
///   side of the space still free, and takes items for as long as that
///   doesn't make its worst aspect ratio worse.
/// - The first row starts at the `(x, y)` corner of `bounds`.
/// - Tiles come back in layout order: largest first, equal sizes in input
///   order. Together they cover `bounds` exactly, with no gaps or overlaps
///   beyond floating-point rounding.
/// - Items of size 0 get no tile. Empty input, or bounds without a positive,
///   finite area, gives no tiles.
///
/// Costs O(n log n) for the sort; the layout itself is a single pass.
pub fn squarify(sizes: impl IntoIterator<Item = u64>, bounds: Rect) -> Vec<Tile> {
    let usable = bounds.w > 0.0
        && bounds.h > 0.0
        && bounds.x.is_finite()
        && bounds.y.is_finite()
        && bounds.area().is_finite();
    if !usable {
        return Vec::new();
    }
    let mut items: Vec<(u64, usize)> = sizes
        .into_iter()
        .enumerate()
        .filter(|&(_, size)| size > 0)
        .map(|(index, size)| (size, index))
        .collect();
    // Ties go in input order, so equal inputs always give equal layouts.
    items.sort_unstable_by_key(|&(size, index)| (Reverse(size), index));
    let total: u128 = items.iter().map(|&(size, _)| u128::from(size)).sum();
    // Area of `bounds` per unit of size.
    let scale = bounds.area() / total as f64;

    let mut tiles = Vec::with_capacity(items.len());
    let mut free = bounds;
    let mut start = 0;
    while start < items.len() {
        let side = free.w.min(free.h);
        let largest = items[start].0 as f64 * scale;
        let mut row_area = largest;
        let mut worst = worst_aspect_ratio(row_area, largest, largest, side);
        let mut end = start + 1;
        while let Some(&(size, _)) = items.get(end) {
            let area = size as f64 * scale;
            // Sizes are descending, so the new item is the row's smallest.
            let grown = worst_aspect_ratio(row_area + area, largest, area, side);
            if grown > worst {
                break;
            }
            row_area += area;
            worst = grown;
            end += 1;
        }
        let last = end == items.len();
        place_row(
            &items[start..end],
            scale,
            row_area,
            last,
            &mut free,
            &mut tiles,
        );
        start = end;
    }
    tiles
}

/// The paper's `worst`: the largest aspect ratio in a row of total area
/// `row_area` lying along a side of length `side`, whose largest and smallest
/// items have areas `max` and `min`.
fn worst_aspect_ratio(row_area: f64, max: f64, min: f64, side: f64) -> f64 {
    let (side2, area2) = (side * side, row_area * row_area);
    (side2 * max / area2).max(area2 / (side2 * min))
}

/// Places a row against the shorter side of `free` (a column at its left
/// edge if `free` is wide, a strip along its top if tall), then shrinks
/// `free` to the space beside the row.
fn place_row(
    row: &[(u64, usize)],
    scale: f64,
    row_area: f64,
    last: bool,
    free: &mut Rect,
    tiles: &mut Vec<Tile>,
) {
    let column = free.w >= free.h;
    let (length, depth) = if column {
        (free.h, free.w)
    } else {
        (free.w, free.h)
    };
    // The last row, and the last item of each row, run to the far edge, so
    // rounding never leaves a gap along the right or bottom of `bounds`.
    let thickness = if last {
        depth
    } else {
        (row_area / length).min(depth)
    };
    let (mut pos, end) = if column {
        (free.y, free.y + free.h)
    } else {
        (free.x, free.x + free.w)
    };
    for (k, &(size, index)) in row.iter().enumerate() {
        let next = if k + 1 == row.len() {
            end
        } else {
            pos + length * (size as f64 * scale / row_area)
        };
        let rect = if column {
            Rect::new(free.x, pos, thickness, next - pos)
        } else {
            Rect::new(pos, free.y, next - pos, thickness)
        };
        tiles.push(Tile { index, rect });
        pos = next;
    }
    if column {
        free.x += thickness;
        free.w -= thickness;
    } else {
        free.y += thickness;
        free.h -= thickness;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// xorshift64*, so the random cases are the same on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn assert_close(actual: Rect, expected: Rect) {
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * (1.0 + b.abs());
        assert!(
            close(actual.x, expected.x)
                && close(actual.y, expected.y)
                && close(actual.w, expected.w)
                && close(actual.h, expected.h),
            "expected {expected:?}, got {actual:?}"
        );
    }

    /// Checks that `tiles` is a valid layout of `sizes` in `bounds`: one tile
    /// per non-zero item, each inside `bounds` with an area proportional to its
    /// size, no two overlapping, and together covering all of `bounds`.
    fn check_layout(sizes: &[u64], bounds: Rect, tiles: &[Tile]) {
        let ctx = || format!("sizes {sizes:?} in {bounds:?}");
        let total: u128 = sizes.iter().map(|&s| u128::from(s)).sum();
        let len_tol = 1e-9 * (bounds.x.abs() + bounds.y.abs() + bounds.w + bounds.h);
        let area_tol = 1e-9 * bounds.area();

        let mut seen = vec![false; sizes.len()];
        for t in tiles {
            assert!(
                sizes[t.index] > 0,
                "zero-size item {} got a tile; {}",
                t.index,
                ctx()
            );
            assert!(!seen[t.index], "item {} got two tiles; {}", t.index, ctx());
            seen[t.index] = true;
        }
        let missing = (0..sizes.len()).find(|&i| sizes[i] > 0 && !seen[i]);
        assert_eq!(missing, None, "item without a tile; {}", ctx());

        let mut covered = 0.0;
        for t in tiles {
            let r = t.rect;
            assert!(
                [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()) && r.w >= 0.0 && r.h >= 0.0,
                "bad tile {r:?}; {}",
                ctx()
            );
            assert!(
                r.x >= bounds.x - len_tol
                    && r.y >= bounds.y - len_tol
                    && r.x + r.w <= bounds.x + bounds.w + len_tol
                    && r.y + r.h <= bounds.y + bounds.h + len_tol,
                "tile {r:?} outside bounds; {}",
                ctx()
            );
            let expected = bounds.area() * sizes[t.index] as f64 / total as f64;
            assert!(
                (r.area() - expected).abs() <= area_tol,
                "tile {r:?} has area {}, expected {expected}; {}",
                r.area(),
                ctx()
            );
            covered += r.area();
        }
        if !tiles.is_empty() {
            assert!(
                (covered - bounds.area()).abs() <= area_tol,
                "covered {covered}; {}",
                ctx()
            );
        }

        for (i, a) in tiles.iter().enumerate() {
            for b in &tiles[i + 1..] {
                let (a, b) = (a.rect, b.rect);
                let iw = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
                let ih = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
                assert!(
                    iw <= len_tol || ih <= len_tol || iw * ih <= area_tol,
                    "tiles {a:?} and {b:?} overlap; {}",
                    ctx()
                );
            }
        }
    }

    #[test]
    fn empty_input_gives_no_tiles() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
        assert!(squarify([], bounds).is_empty());
        assert!(squarify([0, 0, 0], bounds).is_empty());
    }

    #[test]
    fn single_item_fills_the_bounds() {
        let bounds = Rect::new(-12.5, 40.0, 320.0, 7.0);
        let tiles = squarify([42], bounds);
        assert_eq!(
            tiles,
            [Tile {
                index: 0,
                rect: bounds
            }]
        );

        // Zero-size neighbours don't change that, and the index still points
        // at the right item.
        let tiles = squarify([0, 0, 9, 0], bounds);
        assert_eq!(
            tiles,
            [Tile {
                index: 2,
                rect: bounds
            }]
        );
    }

    #[test]
    fn zero_size_items_get_no_tile() {
        let sizes = [5, 0, 3, 0, 1];
        let bounds = Rect::new(0.0, 0.0, 90.0, 10.0);
        let tiles = squarify(sizes, bounds);
        let mut indices: Vec<_> = tiles.iter().map(|t| t.index).collect();
        indices.sort();
        assert_eq!(indices, [0, 2, 4]);
        check_layout(&sizes, bounds, &tiles);
    }

    #[test]
    fn unusable_bounds_give_no_tiles() {
        for bounds in [
            Rect::new(0.0, 0.0, 0.0, 10.0),
            Rect::new(0.0, 0.0, 10.0, 0.0),
            Rect::new(0.0, 0.0, -10.0, 10.0),
            Rect::new(0.0, 0.0, f64::NAN, 10.0),
            Rect::new(0.0, 0.0, f64::INFINITY, 10.0),
            Rect::new(f64::NAN, 0.0, 10.0, 10.0),
        ] {
            assert!(squarify([1, 2, 3], bounds).is_empty(), "{bounds:?}");
        }
    }

    #[test]
    fn equal_items_that_fit_a_grid_become_equal_squares() {
        // (items, bounds, expected side of every tile)
        let cases = [
            (4, Rect::new(0.0, 0.0, 200.0, 200.0), 100.0),
            (9, Rect::new(0.0, 0.0, 300.0, 300.0), 100.0),
            (16, Rect::new(0.0, 0.0, 100.0, 100.0), 25.0),
            (6, Rect::new(0.0, 0.0, 300.0, 200.0), 100.0),
            (6, Rect::new(10.0, 20.0, 200.0, 300.0), 100.0),
            (16, Rect::new(0.0, 0.0, 40.0, 10.0), 5.0),
            (4, Rect::new(0.0, 0.0, 40.0, 10.0), 10.0),
        ];
        for (n, bounds, side) in cases {
            let sizes = vec![7; n];
            let tiles = squarify(sizes.iter().copied(), bounds);
            check_layout(&sizes, bounds, &tiles);
            for t in &tiles {
                let r = t.rect;
                assert!(
                    (r.w - side).abs() < 1e-9 && (r.h - side).abs() < 1e-9,
                    "{n} items in {bounds:?}: tile {r:?} is not a {side}x{side} square"
                );
                // Squares on the grid, not just squares of the right size.
                let on_grid = |v: f64| ((v / side).round() * side - v).abs() < 1e-9;
                assert!(on_grid(r.x - bounds.x) && on_grid(r.y - bounds.y), "{r:?}");
            }
        }
    }

    #[test]
    fn equal_items_stay_close_to_square() {
        // Three equal items in a square can't beat 3:1 with any rows at all
        // (the first cut always leaves a 1:3 strip), so that is the bound for
        // every count.
        for bounds in [
            Rect::new(0.0, 0.0, 100.0, 100.0),
            Rect::new(0.0, 0.0, 160.0, 90.0),
        ] {
            for n in 1..=200 {
                let sizes = vec![1; n];
                let tiles = squarify(sizes.iter().copied(), bounds);
                check_layout(&sizes, bounds, &tiles);
                let worst = tiles
                    .iter()
                    .map(|t| t.rect.aspect_ratio())
                    .fold(1.0, f64::max);
                assert!(
                    worst <= 3.0 + 1e-9,
                    "{n} items in {bounds:?}: worst aspect ratio {worst}"
                );
            }
        }
    }

    #[test]
    fn one_huge_item_among_many_tiny_ones() {
        // The huge item sits in the middle of the input: order doesn't matter.
        let mut sizes = vec![1u64; 1000];
        sizes[500] = 1_000_000;
        let bounds = Rect::new(0.0, 0.0, 160.0, 100.0);
        let tiles = squarify(sizes.iter().copied(), bounds);
        check_layout(&sizes, bounds, &tiles);

        // Largest first, as a full-height column against the left edge.
        let huge = tiles[0];
        assert_eq!(huge.index, 500);
        let width = 160.0 * 1_000_000.0 / 1_000_999.0;
        assert_close(huge.rect, Rect::new(0.0, 0.0, width, 100.0));

        // The tiny ones share the thin strip on the right, and stay near
        // square there (each gets its own row of one).
        for t in &tiles[1..] {
            assert!(t.rect.x >= width - 1e-9, "{t:?}");
            assert!(t.rect.aspect_ratio() < 1.6, "{t:?}");
        }
    }

    #[test]
    fn extreme_size_ratios_stay_finite() {
        let mut sizes = vec![1u64; 1000];
        sizes[0] = u64::MAX;
        sizes.push(u64::MAX);
        let bounds = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let tiles = squarify(sizes.iter().copied(), bounds);
        // The 1-byte items are ~1e-19 of the area: rounding may squash them
        // to zero width, but never to NaN, and never out of bounds.
        check_layout(&sizes, bounds, &tiles);
        assert_eq!(tiles.len(), sizes.len());
        assert!((tiles[0].rect.area() - bounds.area() / 2.0).abs() < 1e-6);
    }

    #[test]
    fn matches_the_worked_example_from_the_paper() {
        // Areas 6, 6, 4, 3, 2, 2, 1 in a 6x4 rectangle. Rows, worked out by
        // hand from the algorithm: [6, 6] as a column on the left, [4, 3] as a
        // strip across the top of the rest, then [2], [2] and [1] as columns.
        let items = [
            ("a", 6),
            ("b", 6),
            ("c", 4),
            ("d", 3),
            ("e", 2),
            ("f", 2),
            ("g", 1),
        ];
        let tiles = squarify(
            items.iter().map(|&(_, size)| size),
            Rect::new(0.0, 0.0, 6.0, 4.0),
        );
        let expected = [
            ("a", Rect::new(0.0, 0.0, 3.0, 2.0)),
            ("b", Rect::new(0.0, 2.0, 3.0, 2.0)),
            ("c", Rect::new(3.0, 0.0, 12.0 / 7.0, 7.0 / 3.0)),
            ("d", Rect::new(3.0 + 12.0 / 7.0, 0.0, 9.0 / 7.0, 7.0 / 3.0)),
            ("e", Rect::new(3.0, 7.0 / 3.0, 1.2, 5.0 / 3.0)),
            ("f", Rect::new(4.2, 7.0 / 3.0, 1.2, 5.0 / 3.0)),
            ("g", Rect::new(5.4, 7.0 / 3.0, 0.6, 5.0 / 3.0)),
        ];
        assert_eq!(tiles.len(), expected.len());
        for (tile, (name, rect)) in tiles.iter().zip(expected) {
            assert_eq!(items[tile.index].0, name);
            assert_close(tile.rect, rect);
        }
    }

    #[test]
    fn a_tie_grows_the_row_as_in_the_paper() {
        // Two equal items in a square: a row of one and a row of both have the
        // same worst aspect ratio, exactly 2. The paper keeps growing the row
        // on a tie, so the items stack instead of standing side by side.
        let tiles = squarify([1, 1], Rect::new(0.0, 0.0, 2.0, 2.0));
        let rects: Vec<Rect> = tiles.iter().map(|t| t.rect).collect();
        assert_eq!(
            rects,
            [Rect::new(0.0, 0.0, 2.0, 1.0), Rect::new(0.0, 1.0, 2.0, 1.0)]
        );
    }

    #[test]
    fn input_order_does_not_change_the_layout() {
        let sizes: Vec<u64> = (1..=60).map(|i| i * i + 7).collect();
        let bounds = Rect::new(5.0, 5.0, 640.0, 480.0);
        let forward = squarify(sizes.iter().copied(), bounds);
        let backward = squarify(sizes.iter().rev().copied(), bounds);
        for (f, b) in forward.iter().zip(&backward) {
            assert_eq!(f.index, sizes.len() - 1 - b.index);
            assert_eq!(f.rect, b.rect);
        }
    }

    #[test]
    fn random_inputs_are_valid_layouts() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..300 {
            let n = rng.below(300) as usize;
            let kind = rng.below(4);
            let equal = 1 + rng.below(1 << 20);
            let sizes: Vec<u64> = (0..n)
                .map(|_| match kind {
                    0 => 1 + rng.below(1000),
                    1 => equal,
                    // Heavy tail: mostly small, a few huge, some zeros.
                    2 => (1e12 * rng.unit().powi(8)) as u64,
                    _ => [0, 1, 1 << 40][rng.below(3) as usize] + rng.below(10),
                })
                .collect();
            let w = 1.0 + 3000.0 * rng.unit();
            let h = match rng.below(4) {
                0 => w / 500.0,
                1 => w * 500.0,
                _ => 1.0 + 3000.0 * rng.unit(),
            };
            let bounds = Rect::new(
                1000.0 * rng.unit() - 500.0,
                1000.0 * rng.unit() - 500.0,
                w,
                h,
            );
            let tiles = squarify(sizes.iter().copied(), bounds);
            check_layout(&sizes, bounds, &tiles);
        }
    }
}
