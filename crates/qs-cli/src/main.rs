//! Headless QuickSpace scanner: scans a folder, then prints timing, totals
//! and the largest folders and files. For benchmarks and debugging.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use qs_model::{FLAG_READ_ERROR, Kind, Node, ROOT, Tree};
use qs_scan::{Method, ScanOptions, Strategy, default_threads, scan};
use qs_view::View;

const USAGE: &str = "\
Usage: qs-cli <PATH> [options]

Scans PATH and prints the largest folders and files. A whole NTFS drive
(e.g. C:\\) is read from its MFT when run as administrator; everything else
is scanned by walking folders.

Options:
  -t, --threads <N>  Worker threads [default: logical CPUs]
      --walk         Always walk folders, never read the MFT
      --mft          Only read the MFT; fail instead of walking
  -n, --top <N>      Rows per list [default: 20]; 0 prints only the summary
  -a, --apparent     Rank by logical size instead of size on disk
      --errors       List the folders that couldn't be read
      --layout <WxH> Time the treemap frame (layout + encoding) of the root,
                     the largest folders and the widest folder at WxH pixels
  -h, --help         Show this help";

struct Args {
    path: PathBuf,
    threads: usize,
    strategy: Strategy,
    top: usize,
    apparent: bool,
    errors: bool,
    layout: Option<(f64, f64)>,
}

fn parse_args() -> Result<Args, String> {
    let mut path = None;
    let mut threads = default_threads();
    let mut strategy = Strategy::Auto;
    let mut top = 20;
    let mut apparent = false;
    let mut errors = false;
    let mut layout = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let mut number = |name: &str| -> Result<usize, String> {
            let value = args.next().ok_or(format!("{name} needs a value"))?;
            value
                .to_str()
                .and_then(|v| v.parse().ok())
                .ok_or(format!("{name}: expected a number"))
        };
        match arg.to_str() {
            Some("-h" | "--help") => return Err(String::new()),
            Some("-t" | "--threads") => threads = number("--threads")?.max(1),
            Some("-n" | "--top") => top = number("--top")?,
            Some("--walk") => strategy = Strategy::Walk,
            Some("--mft") => strategy = Strategy::Mft,
            Some("-a" | "--apparent") => apparent = true,
            Some("--errors") => errors = true,
            Some("--layout") => {
                let value = args.next().ok_or("--layout needs a value")?;
                layout = Some(
                    value
                        .to_str()
                        .and_then(|v| v.split_once('x'))
                        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                        .filter(|&(w, h): &(f64, f64)| w > 0.0 && h > 0.0)
                        .ok_or("--layout: expected WxH, e.g. 1920x1080")?,
                );
            }
            Some(flag) if flag.starts_with('-') && flag.len() > 1 => {
                return Err(format!("unknown option {flag}"));
            }
            _ if path.is_none() => path = Some(PathBuf::from(arg)),
            _ => return Err(format!("unexpected argument {}", arg.to_string_lossy())),
        }
    }
    let path = path.ok_or("missing PATH")?;
    Ok(Args {
        path,
        threads,
        strategy,
        top,
        apparent,
        errors,
        layout,
    })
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

    let live = std::io::stderr().is_terminal();
    let options = ScanOptions {
        threads: args.threads,
        strategy: args.strategy,
        ..Default::default()
    };
    let result = scan(&args.path, &options, |_, stats, _| {
        if !live {
            return;
        }
        let what = match stats.fraction {
            Some(done) => format!("reading the MFT: {:.0}%", done * 100.0),
            None => "scanning".into(),
        };
        eprint!(
            "\r  {what}: {} files, {} folders, {:.1} s",
            group(stats.files),
            group(stats.dirs),
            stats.elapsed.as_secs_f64()
        );
    });
    if live {
        eprint!("\r{:72}\r", "");
    }
    let scan = match result {
        Ok(scan) => scan,
        Err(e) => {
            eprintln!("error: can't scan {}: {e}", args.path.display());
            return ExitCode::FAILURE;
        }
    };
    let (tree, stats) = (&scan.tree, &scan.stats);
    let root = tree.node(ROOT);

    let how = match scan.engine.method {
        Method::Mft => "by reading the MFT".to_string(),
        Method::Walk => format!("by walking folders with {} threads", options.threads),
    };
    println!(
        "Scanned {} in {:.3} s {how}",
        tree.path_lossy(ROOT),
        stats.elapsed.as_secs_f64()
    );
    if let Some(reason) = &scan.engine.fallback {
        println!("  (MFT not used: {reason})");
    }
    println!(
        "  {} files, {} folders, {} unreadable folders",
        group(stats.files),
        group(stats.dirs),
        group(stats.unreadable_dirs)
    );
    println!(
        "  Total: {} on disk, {} logical",
        human(root.alloc()),
        human(root.size())
    );
    println!(
        "  Tree: {} nodes, {} in memory ({} B/node + {} of names)",
        group(tree.len() as u64),
        human(tree.heap_bytes() as u64),
        size_of::<Node>(),
        human(tree.name_bytes() as u64)
    );

    let query = Instant::now();
    let key = if args.apparent {
        Node::size
    } else {
        Node::alloc
    };
    let dirs = tree.top_n(args.top, |id, n| id != ROOT && n.kind() == Kind::Dir, key);
    let files = tree.top_n(args.top, |_, n| n.kind() != Kind::Dir, key);
    let query = query.elapsed();
    let ranked_by = if args.apparent {
        "logical size"
    } else {
        "size on disk"
    };

    if args.top > 0 {
        println!("\nLargest {} folders by {ranked_by}", dirs.len());
        println!(
            "  {:>10}  {:>10}  {:>11}  Path",
            "On disk", "Logical", "Items"
        );
        for &id in &dirs {
            let n = tree.node(id);
            let partial = if n.flags() & FLAG_READ_ERROR != 0 {
                "  (incomplete)"
            } else {
                ""
            };
            println!(
                "  {:>10}  {:>10}  {:>11}  {}{partial}",
                human(n.alloc()),
                human(n.size()),
                group(n.items() as u64),
                tree.path_lossy(id)
            );
        }
        println!("\nLargest {} files by {ranked_by}", files.len());
        println!("  {:>10}  {:>10}  Path", "On disk", "Logical");
        for &id in &files {
            let n = tree.node(id);
            println!(
                "  {:>10}  {:>10}  {}",
                human(n.alloc()),
                human(n.size()),
                tree.path_lossy(id)
            );
        }
        println!(
            "\n(top-{} queries over {} nodes: {:.1} ms)",
            args.top,
            group(tree.len() as u64),
            query.as_secs_f64() * 1e3
        );
    }

    if args.errors {
        println!("\nUnreadable folders");
        print_unreadable(tree);
    }
    if let Some((width, height)) = args.layout {
        time_layouts(tree, width, height);
    }
    ExitCode::SUCCESS
}

/// What a click in the app costs: one frame of a folder, from the finished tree.
fn time_layouts(tree: &Tree, width: f64, height: f64) {
    let widest = (0..tree.len() as u32)
        .max_by_key(|&id| tree.node(id).children().len())
        .unwrap_or(ROOT);
    let mut folders = vec![ROOT];
    folders.extend(tree.top_n(8, |id, n| id != ROOT && n.kind() == Kind::Dir, Node::alloc));
    folders.push(widest);

    println!("\nTreemap frames at {width}x{height} (median of 7 runs)");
    println!(
        "  {:>8}  {:>7}  {:>9}  {:>9}  Folder",
        "Time", "Tiles", "Frame", "Children"
    );
    for id in folders {
        let view = View {
            folder: id,
            width,
            height,
            max_depth: None,
        };
        let mut runs: Vec<Duration> = Vec::new();
        let mut bytes = 0;
        for _ in 0..7 {
            let start = Instant::now();
            bytes = qs_view::frame(tree, view, "").len();
            runs.push(start.elapsed());
        }
        runs.sort();
        let tiles = qs_view::layout(tree, id, width, height, view.max_depth).len();
        println!(
            "  {:>5.2} ms  {:>7}  {:>9}  {:>9}  {}",
            runs[runs.len() / 2].as_secs_f64() * 1e3,
            group(tiles as u64),
            human(bytes as u64),
            group(tree.node(id).children().len() as u64),
            tree.path_lossy(id)
        );
    }
}

fn print_unreadable(tree: &Tree) {
    for (id, n) in tree.nodes().iter().enumerate() {
        if n.flags() & FLAG_READ_ERROR != 0 {
            println!("  {}", tree.path_lossy(id as u32));
        }
    }
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}
