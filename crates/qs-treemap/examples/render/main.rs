//! Writes an HTML page that draws squarified layouts, to check them by eye
//! before the real renderer exists. Layouts are computed here in Rust; the
//! page only draws the rectangles.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use qs_treemap::{Rect, squarify};

const USAGE: &str = "\
Usage: cargo run -p qs-treemap --example render -- [FILE] [options]

Writes an HTML page showing squarified layouts of built-in test cases, or of
FILE: a list you create first, one item per line as \"<size> <name>\". For
example, the files and folder totals directly inside a folder (PowerShell):

  Get-ChildItem C:\\some\\folder -Force | ForEach-Object {
    $size = if ($_.PSIsContainer) { (Get-ChildItem $_.FullName -Recurse -File -Force -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum } else { $_.Length }
    \"$([long]$size) $($_.Name)\" } > sizes.txt

Options:
  -o, --out <PATH>  Output file [default: target/treemap-preview.html]
  -s, --size <WxH>  Layout size in CSS pixels for FILE [default: 1200x800]
      --open        Open the page in the default browser
  -h, --help        Show this help";

const PAGE: &str = include_str!("page.html");

/// Padding between a nested folder's edge and its children, in pixels.
const PAD: f64 = 2.0;
const WIDE: (f64, f64) = (480.0, 300.0);
const TALL: (f64, f64) = (200.0, 300.0);

struct Node {
    name: String,
    size: u64,
    parent: Option<usize>,
    children: Vec<usize>,
}

/// A tree to lay out. Node 0 is the root and isn't drawn; a flat case is a
/// root with only leaves below it.
struct Case {
    title: String,
    note: String,
    nodes: Vec<Node>,
    views: Vec<(f64, f64)>,
}

impl Case {
    fn new(title: &str, note: &str, views: &[(f64, f64)]) -> Case {
        Case {
            title: title.into(),
            note: note.into(),
            nodes: vec![Node {
                name: String::new(),
                size: 0,
                parent: None,
                children: Vec::new(),
            }],
            views: views.to_vec(),
        }
    }

    fn flat(title: &str, note: &str, views: &[(f64, f64)], sizes: &[u64]) -> Case {
        let mut case = Case::new(title, note, views);
        for (i, &size) in sizes.iter().enumerate() {
            case.add(0, format!("#{} ({size})", i + 1), size);
        }
        case.finish()
    }

    fn add(&mut self, parent: usize, name: String, size: u64) -> usize {
        let id = self.nodes.len();
        self.nodes.push(Node {
            name,
            size,
            parent: Some(parent),
            children: Vec::new(),
        });
        self.nodes[parent].children.push(id);
        id
    }

    /// Adds each node's size to its ancestors (children always come after
    /// their parent, so one reverse pass is enough).
    fn finish(mut self) -> Case {
        for id in (1..self.nodes.len()).rev() {
            let (size, parent) = (self.nodes[id].size, self.nodes[id].parent.unwrap());
            self.nodes[parent].size += size;
        }
        self
    }
}

/// A drawn rectangle. `hue` is the size rank of its top-level ancestor, from
/// 0 (largest) to 1 (smallest).
struct Placed {
    node: usize,
    depth: u32,
    hue: f64,
    rect: Rect,
}

fn place(
    case: &Case,
    id: usize,
    bounds: Rect,
    depth: u32,
    hue: Option<f64>,
    out: &mut Vec<Placed>,
) {
    let children = &case.nodes[id].children;
    let tiles = squarify(children.iter().map(|&c| case.nodes[c].size), bounds);
    let last_rank = tiles.len().saturating_sub(1).max(1) as f64;
    for (rank, tile) in tiles.iter().enumerate() {
        let child = children[tile.index];
        let hue = hue.unwrap_or(rank as f64 / last_rank);
        out.push(Placed {
            node: child,
            depth,
            hue,
            rect: tile.rect,
        });
        let r = tile.rect;
        let inner = Rect::new(r.x + PAD, r.y + PAD, r.w - 2.0 * PAD, r.h - 2.0 * PAD);
        if inner.w >= 4.0 && inner.h >= 4.0 {
            place(case, child, inner, depth + 1, Some(hue), out);
        }
    }
}

fn builtin_cases() -> Vec<Case> {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut cases = vec![
        Case::flat(
            "Worked example from the paper",
            "Sizes 6, 6, 4, 3, 2, 2, 1 in a 6:4 box. Expect [6, 6] as a column on the left, \
             [4, 3] across the top of the rest, then 2, 2, 1 side by side below them.",
            &[(480.0, 320.0), TALL],
            &[6, 6, 4, 3, 2, 2, 1],
        ),
        Case::flat(
            "16 equal items",
            "In a square this must be a 4\u{d7}4 grid of exact squares.",
            &[(300.0, 300.0), WIDE, TALL],
            &[1; 16],
        ),
        Case::flat(
            "7 equal items",
            "No exact grid exists. Worst aspect ratio should stay at or under 3.",
            &[(300.0, 300.0), WIDE, TALL],
            &[1; 7],
        ),
    ];

    let mut huge = vec![25u64; 400];
    huge[137] = 20_000;
    cases.push(Case::flat(
        "One huge item among 400 tiny ones",
        "The huge item (2/3 of the total, placed mid-input) should take the full-height first column; \
         the tiny ones should fill the rest as near-squares. The unit tests cover a 1,000,000:1 ratio \
         too, which is invisible at this size.",
        &[WIDE, TALL],
        &huge,
    ));

    let sizes: Vec<u64> = (0..300).map(|_| rng.heavy_tail()).collect();
    cases.push(Case::flat(
        "300 items with heavy-tailed sizes",
        "Roughly what a real folder looks like: a few big files, a long tail of small ones.",
        &[WIDE, TALL],
        &sizes,
    ));

    let mut nested = Case::new(
        "Nested, three levels",
        "One squarify call per folder, 2px padding per level. Colors follow the top-level folder.",
        &[(720.0, 450.0), (300.0, 450.0)],
    );
    for d in 0..8 {
        let dir = nested.add(0, format!("dir-{d}"), 0);
        for f in 0..3 + rng.below(20) {
            if rng.below(4) == 0 {
                let sub = nested.add(dir, format!("dir-{d}-{f}"), 0);
                for g in 0..2 + rng.below(12) {
                    nested.add(sub, format!("file-{g}.bin"), rng.heavy_tail());
                }
            } else {
                nested.add(dir, format!("file-{f}.dat"), rng.heavy_tail());
            }
        }
    }
    cases.push(nested.finish());

    cases.push(Case::flat(
        "Single item, with zero-size neighbours",
        "Sizes 0, 0, 5, 0. Only the 5 gets a tile, and it fills the box.",
        &[WIDE, TALL],
        &[0, 0, 5, 0],
    ));
    cases
}

fn file_case(path: &Path, size: (f64, f64)) -> Result<Case, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    // Windows PowerShell 5.1's `>` writes UTF-16 with a byte order mark.
    let text = match bytes.as_slice() {
        [0xff, 0xfe, rest @ ..] => char::decode_utf16(
            rest.chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]])),
        )
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect(),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    };
    let mut case = Case::new(&path.display().to_string(), "", &[size]);
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (size, name) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let size = size
            .parse()
            .map_err(|_| format!("{}:{}: expected \"<size> <name>\"", path.display(), i + 1))?;
        case.add(0, name.trim().to_owned(), size);
    }
    case.note = format!("{} items read from the file.", case.nodes.len() - 1);
    Ok(case.finish())
}

fn render(cases: &[Case]) -> String {
    let mut js = String::from("[");
    for (i, case) in cases.iter().enumerate() {
        if i > 0 {
            js.push(',');
        }
        js.push_str("\n{\"title\":");
        json_str(&mut js, &case.title);
        js.push_str(",\"note\":");
        json_str(&mut js, &case.note);
        js.push_str(",\"nodes\":[");
        for (id, n) in case.nodes.iter().enumerate() {
            if id > 0 {
                js.push(',');
            }
            js.push('[');
            json_str(&mut js, &n.name);
            let parent = n.parent.map_or(-1, |p| p as i64);
            let _ = write!(js, ",{},{parent},{}]", n.size, !n.children.is_empty() as u8);
        }
        js.push_str("],\"views\":[");
        for (v, &(w, h)) in case.views.iter().enumerate() {
            let mut placed = Vec::new();
            place(case, 0, Rect::new(0.0, 0.0, w, h), 1, None, &mut placed);
            // Aspect ratios over the leaves only: folder frames are covered.
            let leaves: Vec<Rect> = placed
                .iter()
                .filter(|p| case.nodes[p.node].children.is_empty())
                .map(|p| p.rect)
                .collect();
            let worst = leaves.iter().map(Rect::aspect_ratio).fold(0.0, f64::max);
            let area: f64 = leaves.iter().map(Rect::area).sum();
            let mean = leaves
                .iter()
                .map(|r| r.area() * r.aspect_ratio())
                .sum::<f64>()
                / area;

            if v > 0 {
                js.push(',');
            }
            let _ = write!(
                js,
                "{{\"w\":{w},\"h\":{h},\"leaves\":{},\"worst\":",
                leaves.len()
            );
            json_num(&mut js, worst);
            js.push_str(",\"mean\":");
            json_num(&mut js, mean);
            js.push_str(",\"tiles\":[");
            for (t, p) in placed.iter().enumerate() {
                if t > 0 {
                    js.push(',');
                }
                let r = p.rect;
                let _ = write!(
                    js,
                    "[{},{},{:.3},{:.3},{:.3},{:.3},{:.3}]",
                    p.node, p.depth, p.hue, r.x, r.y, r.w, r.h
                );
            }
            js.push_str("]}");
        }
        js.push_str("]}");
    }
    js.push_str("\n]");
    PAGE.replace("/*CASES*/[]", &js)
}

fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            // Keeps a name like "</script>" from ending the script block.
            '<' => out.push_str("\\u003c"),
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
        out.push_str("null");
    }
}

/// xorshift64*, so the built-in cases look the same on every run.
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

    /// Pareto-distributed (alpha 1.1): many small values, a few very large.
    fn heavy_tail(&mut self) -> u64 {
        let unit = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        (1000.0 / (1.0 - unit).powf(1.0 / 1.1)).min(1e12) as u64
    }
}

struct Args {
    file: Option<PathBuf>,
    out: PathBuf,
    size: (f64, f64),
    open: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        file: None,
        out: PathBuf::from("target/treemap-preview.html"),
        size: (1200.0, 800.0),
        open: false,
    };
    let mut argv = std::env::args_os().skip(1);
    while let Some(arg) = argv.next() {
        let mut value = |name: &str| argv.next().ok_or(format!("{name} needs a value"));
        match arg.to_str() {
            Some("-h" | "--help") => return Err(String::new()),
            Some("-o" | "--out") => args.out = value("--out")?.into(),
            Some("-s" | "--size") => {
                let v = value("--size")?;
                args.size = v
                    .to_str()
                    .and_then(|v| v.split_once('x'))
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .filter(|&(w, h): &(f64, f64)| w > 0.0 && h > 0.0)
                    .ok_or("--size: expected WxH, e.g. 1200x800")?;
            }
            Some("--open") => args.open = true,
            Some(flag) if flag.starts_with('-') && flag.len() > 1 => {
                return Err(format!("unknown option {flag}"));
            }
            _ if args.file.is_none() => args.file = Some(arg.into()),
            _ => return Err(format!("unexpected argument {}", arg.to_string_lossy())),
        }
    }
    Ok(args)
}

fn open_in_browser(path: &Path) -> std::io::Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(program).arg(path).spawn().map(drop)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(msg) if msg.is_empty() => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("error: {msg}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let cases = match &args.file {
        None => builtin_cases(),
        Some(file) => match file_case(file, args.size) {
            Ok(case) => vec![case],
            Err(msg) => {
                eprintln!("error: {msg}\n\n{USAGE}");
                return ExitCode::FAILURE;
            }
        },
    };

    let out = std::path::absolute(&args.out).unwrap_or(args.out);
    let written = out
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&out, render(&cases)));
    if let Err(e) = written {
        eprintln!("error: can't write {}: {e}", out.display());
        return ExitCode::FAILURE;
    }
    println!("Wrote {}", out.display());
    if args.open {
        if let Err(e) = open_in_browser(&out) {
            eprintln!("error: can't open a browser: {e}");
        }
    }
    ExitCode::SUCCESS
}
