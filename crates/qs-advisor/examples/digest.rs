//! Scans a folder and prints what the advisor would send about it, with sizes
//! and timings. Sends nothing.
//!
//!     cargo run --release -p qs-advisor --example digest -- C:\Users\me
//!     cargo run --release -p qs-advisor --example digest -- C:\Users\me --redact

use std::path::PathBuf;
use std::time::Instant;

use qs_advisor::{Digest, Options, current_user_names};
use qs_scan::{ScanOptions, scan};

fn main() {
    let mut path = None;
    let mut redact = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--redact" => redact = true,
            _ => path = Some(PathBuf::from(arg)),
        }
    }
    let Some(path) = path else {
        eprintln!("usage: digest <folder> [--redact]");
        std::process::exit(2);
    };

    let started = Instant::now();
    let scanned = scan(&path, &ScanOptions::default(), |_, _, _| {}).expect("scan failed");
    eprintln!(
        "scanned {} nodes in {:.1} s",
        scanned.tree.len(),
        started.elapsed().as_secs_f64()
    );

    let options = Options {
        user_names: if redact {
            current_user_names()
        } else {
            Vec::new()
        },
        ..Options::default()
    };
    let started = Instant::now();
    let digest = Digest::build(&scanned.tree, &options);
    let built = started.elapsed();
    let payload = digest.payload();
    eprintln!(
        "digest: {} candidates, built in {:.0} ms, {} bytes (about {} tokens)",
        digest.candidates.len(),
        built.as_secs_f64() * 1e3,
        payload.len(),
        payload.len() / 4
    );
    println!("{payload}");
}
