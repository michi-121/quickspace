//! The advisor end to end: a synthetic tree in, a digest out, a mock
//! OpenRouter in the middle, validated advice back.
//!
//! The fixture is a Windows drive (`C:\Users\me\...`, `C:\Windows`), so these
//! tests run on Windows. The pieces that don't depend on it (the pattern
//! table, redaction, the client's error mapping) are unit tests in the crate.

#![cfg(windows)]

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime};

use qs_advisor::{
    Action, Client, Confidence, Digest, Error, Options, Risk, analyze, prompt, response,
};
use qs_model::{Kind, NewEntry, ROOT, Tree};
use serde_json::{Value, json};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

enum E {
    F(&'static str, u64),
    D(&'static str, Vec<E>),
}
use E::{D, F};

/// Builds a tree breadth first, the way the scanners do: a folder's children
/// take one contiguous range, after their parent.
fn build(root: &str, entries: Vec<E>) -> Tree {
    let mut tree = Tree::new(root.as_bytes());
    let mut next = 1u32;
    let mut queue = VecDeque::from([(ROOT, entries)]);
    while let Some((dir, es)) = queue.pop_front() {
        let first = next;
        next += es.len() as u32;
        let (mut names, mut news) = (Vec::new(), Vec::new());
        for e in &es {
            let (name, kind, size) = match e {
                F(n, s) => (*n, Kind::File, *s),
                D(n, _) => (*n, Kind::Dir, 0),
            };
            news.push(NewEntry {
                name_off: names.len() as u32,
                name_len: name.len() as u16,
                kind,
                flags: 0,
                size,
                alloc: size,
            });
            names.extend_from_slice(name.as_bytes());
        }
        tree.attach_children(dir, first, &news, &names);
        for (i, e) in es.into_iter().enumerate() {
            if let D(_, kids) = e {
                queue.push_back((first + i as u32, kids));
            }
        }
    }
    tree.validate().unwrap();
    tree
}

fn sample() -> Tree {
    build(
        r"C:\",
        vec![
            F("pagefile.sys", 8 * GIB),
            D(
                "Windows",
                vec![
                    D("WinSxS", vec![F("blob.dll", 3 * GIB)]),
                    D("Temp", vec![F("x.tmp", 200 * MIB)]),
                ],
            ),
            D(
                "Users",
                vec![D(
                    "me",
                    vec![
                        D(
                            "Downloads",
                            vec![
                                F("setup.iso", 2 * GIB),
                                F("clip.mkv", GIB),
                                F("notes.txt", 1024),
                            ],
                        ),
                        D(
                            "AppData",
                            vec![D(
                                "Local",
                                vec![D(
                                    "Temp",
                                    vec![
                                        F("junk.bin", 300 * MIB),
                                        D("Cache", vec![F("c.bin", 20 * MIB)]),
                                    ],
                                )],
                            )],
                        ),
                        D(
                            "proj",
                            vec![
                                F("Cargo.toml", 500),
                                D("target", vec![F("deps.rlib", 900 * MIB)]),
                                D("src", vec![F("main.rs", 2000)]),
                            ],
                        ),
                        D(
                            "web",
                            vec![
                                D("node_modules", vec![F("big.js", 400 * MIB)]),
                                D("target", vec![F("t.bin", 5 * MIB)]),
                            ],
                        ),
                        D("Photos", vec![F("holiday.raw", 1500 * MIB)]),
                    ],
                )],
            ),
        ],
    )
}

fn options() -> Options {
    Options {
        user_names: vec!["me".into()],
        ..Options::default()
    }
}

fn id_of(d: &Digest, path: &str) -> usize {
    d.candidates
        .iter()
        .position(|c| c.path == path)
        .unwrap_or_else(|| {
            panic!(
                "{path} is not a candidate; have {:#?}",
                d.candidates.iter().map(|c| &c.path).collect::<Vec<_>>()
            )
        })
}

fn has(d: &Digest, path: &str) -> bool {
    d.candidates.iter().any(|c| c.path == path)
}

fn p(rest: &str) -> String {
    format!(r"C:\{rest}")
}

#[test]
fn digest_lists_patterns_and_large_items() {
    let d = Digest::build(&sample(), &options());

    // Known patterns surface, with a reason.
    let nm = &d.candidates[id_of(&d, &p(r"Users\me\web\node_modules"))];
    assert!(
        nm.why.iter().any(|w| w.contains("JavaScript dependencies")),
        "{:?}",
        nm.why
    );
    let rust = &d.candidates[id_of(&d, &p(r"Users\me\proj\target"))];
    assert!(rust.why.iter().any(|w| w.contains("Rust build output")));
    assert!(has(&d, &p(r"Users\me\Downloads\setup.iso")));
    assert!(has(&d, &p(r"Users\me\Photos\holiday.raw")));

    // A `target` with no Cargo.toml beside it isn't a Rust build directory.
    // (It is too small to be listed on size alone.)
    assert!(!has(&d, &p(r"Users\me\web\target")));

    // A pattern match inside a larger one is folded into the outer one. (The
    // Cache is under the outline's size floor, so nothing else lists it.)
    assert!(has(&d, &p(r"Users\me\AppData\Local\Temp")));
    assert!(!has(&d, &p(r"Users\me\AppData\Local\Temp\Cache")));

    // Ids are positions, and the list is largest first.
    assert!(d.candidates.windows(2).all(|w| w[0].bytes >= w[1].bytes));

    // Small files are left out.
    assert!(!has(&d, &p(r"Users\me\Downloads\notes.txt")));
}

#[test]
fn a_chain_of_single_purpose_folders_is_listed_once() {
    // a > b > c holds two files: only `c`, where the space divides, says
    // anything the files don't.
    let tree = build(
        r"C:\",
        vec![D(
            "a",
            vec![D(
                "b",
                vec![D("c", vec![F("x.bin", 100 * MIB), F("y.bin", 100 * MIB)])],
            )],
        )],
    );
    let d = Digest::build(&tree, &options());
    assert!(
        !has(&d, &p("a")) && !has(&d, &p(r"a\b")),
        "pass-through folders repeat their child"
    );
    assert!(has(&d, &p(r"a\b\c")));
    assert!(has(&d, &p(r"a\b\c\x.bin")) && has(&d, &p(r"a\b\c\y.bin")));
}

#[test]
fn system_paths_are_marked_protected() {
    let d = Digest::build(&sample(), &options());
    assert!(d.candidates[id_of(&d, &p("pagefile.sys"))].protected);
    assert!(d.candidates[id_of(&d, &p(r"Windows\WinSxS"))].protected);
    assert!(!d.candidates[id_of(&d, &p(r"Users\me\Downloads\setup.iso"))].protected);
}

#[test]
fn payload_is_valid_json_and_hides_the_user_name() {
    let d = Digest::build(&sample(), &options());
    let text = d.payload();
    let v: Value = serde_json::from_str(&text).expect("the payload is JSON");

    assert!(
        !text.contains(r"\me\") && !text.contains("/me/"),
        "user name leaked:\n{text}"
    );
    assert!(text.contains("<user>"));
    let candidates = v["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), d.candidates.len());
    for (i, c) in candidates.iter().enumerate() {
        assert_eq!(c["id"], i);
    }
    assert_eq!(v["total_bytes"], d.total_bytes);
    assert!(
        v["file_types"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["ext"] == "iso")
    );
    // One candidate per line: readable in the consent dialog.
    assert!(text.lines().count() > candidates.len());
}

#[test]
fn deleted_items_and_everything_below_them_disappear() {
    let mut tree = sample();
    let before = Digest::build(&tree, &options());
    let web = before.candidates[id_of(&before, &p(r"Users\me\web\node_modules"))].node;
    tree.remove(web);

    let after = Digest::build(&tree, &options());
    assert!(
        !after
            .candidates
            .iter()
            .any(|c| c.path.contains("node_modules"))
    );
    assert!(after.total_bytes < before.total_bytes);
    let js = |d: &Digest| d.types.iter().find(|t| t.ext == "js").map(|t| t.bytes);
    assert_eq!(js(&before), Some(400 * MIB));
    assert_eq!(js(&after), None);
}

#[test]
fn file_age_is_read_from_the_disk() {
    let dir = std::env::temp_dir().join(format!("qs-advisor-age-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("old.iso");
    let f = std::fs::File::create(&file).unwrap();
    let now = SystemTime::now();
    f.set_modified(now - Duration::from_secs(400 * 86_400))
        .unwrap();
    drop(f);

    // The tree claims the file is big; the disk only supplies its time.
    let tree = build(
        dir.to_str().unwrap(),
        vec![F("old.iso", 4 * GIB), F("gone.iso", 4 * GIB)],
    );
    let d = Digest::build(
        &tree,
        &Options {
            now,
            ..Options::default()
        },
    );
    let age = |name: &str| {
        d.candidates
            .iter()
            .find(|c| c.name == name)
            .unwrap()
            .age_days
    };
    assert_eq!(age("old.iso"), Some(400));
    assert_eq!(
        age("gone.iso"),
        None,
        "a file that no longer exists has no age"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

fn advice_json(digest: &Digest) -> Value {
    let id = |suffix: &str| {
        digest
            .candidates
            .iter()
            .position(|c| c.path.ends_with(suffix))
            .unwrap()
    };
    json!({
        "summary": "  Most space is in\n build output and a disk image. ",
        "recommendations": [
            { "candidate": id("node_modules"), "title": "npm packages", "reason": "Reinstalled by npm.",
              "impact": "npm downloads them again.", "category": "build_or_dependencies",
              "action": "delete", "risk": "safe", "confidence": "high", "how_to": "" },
            { "candidate": id("setup.iso"), "title": "Old installer", "reason": "An old disk image.",
              "impact": "Download it again if needed.", "category": "installers_and_images",
              "action": "delete", "risk": "low", "confidence": "high", "how_to": "" },
            { "candidate": id("WinSxS"), "title": "Component store", "reason": "Huge.",
              "impact": "Windows breaks.", "category": "system",
              "action": "delete", "risk": "safe", "confidence": "high", "how_to": "Run DISM." },
            { "candidate": id("holiday.raw"), "title": "Photos", "reason": "Yours.",
              "impact": "Photos are gone.", "category": "media",
              "action": "move_or_archive", "risk": "medium", "confidence": "high", "how_to": "" },
            { "candidate": id("setup.iso"), "title": "Duplicate", "reason": "Repeated.",
              "impact": "-", "category": "cache",
              "action": "delete", "risk": "safe", "confidence": "high", "how_to": "" },
            { "candidate": 9999, "title": "Invented", "reason": "No such candidate.",
              "impact": "-", "category": "cache",
              "action": "delete", "risk": "safe", "confidence": "high", "how_to": "" },
            { "candidate": -1, "title": "Negative", "reason": "No.",
              "impact": "-", "category": "cache",
              "action": "delete", "risk": "safe", "confidence": "high", "how_to": "" }
        ],
        "tips": ["Run Storage Sense.", "", "b", "c", "d", "e", "f", "g"]
    })
}

#[test]
fn advice_is_held_to_the_digest() {
    let d = Digest::build(&sample(), &options());
    let advice = response::parse(&advice_json(&d).to_string(), &d).unwrap();

    let titles: Vec<&str> = advice
        .recommendations
        .iter()
        .map(|r| r.title.as_str())
        .collect();
    assert_eq!(
        titles,
        ["npm packages", "Old installer", "Component store", "Photos"],
        "invented, negative and repeated ids are dropped"
    );

    let sxs = &advice.recommendations[2];
    assert!(sxs.protected);
    assert_eq!(
        sxs.action,
        Action::UseSystemTool,
        "a protected item is never a delete"
    );
    assert!(sxs.risk >= Risk::Medium, "and never 'safe'");
    assert_eq!(sxs.how_to.as_deref(), Some("Run DISM."));

    // Only the safe and low-risk deletions count: node_modules and the iso.
    assert_eq!(advice.reclaimable_bytes, 400 * MIB + 2 * GIB);
    assert_eq!(
        advice.summary,
        "Most space is in build output and a disk image."
    );
    assert_eq!(
        advice.tips.len(),
        6,
        "empty tips are dropped and the rest capped"
    );
}

#[test]
fn a_folder_and_what_is_inside_it_count_once() {
    let d = Digest::build(&sample(), &options());
    let folder = id_of(&d, &p(r"Users\me\Downloads"));
    let inside = id_of(&d, &p(r"Users\me\Downloads\setup.iso"));
    let rec = |id: usize, title: &str| {
        json!({ "candidate": id, "title": title, "reason": "r", "impact": "i",
                "category": "old_downloads", "action": "delete", "risk": "low",
                "confidence": "high", "how_to": "" })
    };
    let text = json!({
        "summary": "s", "tips": [],
        "recommendations": [rec(inside, "The installer"), rec(folder, "The whole folder")]
    });
    let advice = response::parse(&text.to_string(), &d).unwrap();
    assert_eq!(advice.recommendations.len(), 2);
    assert_eq!(
        advice.reclaimable_bytes, d.candidates[folder].bytes,
        "the installer is inside the folder, so only the folder counts"
    );
}

#[test]
fn unusable_answers_are_errors_not_empty_advice() {
    let d = Digest::build(&sample(), &options());
    assert!(matches!(
        response::parse("I can't help with that.", &d),
        Err(Error::Malformed(_))
    ));
    assert!(matches!(
        response::parse("{\"summary\":\"x\",\"recommendations\":[]}", &d),
        Err(Error::Malformed(_))
    ));
    let all_invented = json!({"summary":"s","recommendations":[{"candidate":12345,"title":"t","reason":"r","impact":"i","category":"cache","action":"delete","risk":"safe","confidence":"high","how_to":""}],"tips":[]});
    assert!(matches!(
        response::parse(&all_invented.to_string(), &d),
        Err(Error::Malformed(_))
    ));
}

fn answer(digest: &Digest, picks: &[(usize, &str, &str, &str)]) -> Value {
    let recs: Vec<Value> = picks
        .iter()
        .map(|&(id, action, risk, confidence)| {
            json!({ "candidate": id, "title": format!("item {id}"), "reason": "r", "impact": "i",
                    "category": "other", "action": action, "risk": risk,
                    "confidence": confidence, "how_to": "" })
        })
        .collect();
    let _ = digest;
    json!({ "summary": "s", "recommendations": recs, "tips": [] })
}

#[test]
fn a_guess_never_becomes_a_delete_button_or_reads_as_safe() {
    let d = Digest::build(&sample(), &options());
    let nm = id_of(&d, &p(r"Users\me\web\node_modules"));
    let iso = id_of(&d, &p(r"Users\me\Downloads\setup.iso"));
    let clip = id_of(&d, &p(r"Users\me\Downloads\clip.mkv"));
    let advice = response::parse(
        &answer(
            &d,
            &[
                (nm, "delete", "safe", "low"),
                (iso, "delete", "safe", "medium"),
                (clip, "delete", "safe", "high"),
            ],
        )
        .to_string(),
        &d,
    )
    .unwrap();
    let by = |name: &str| {
        advice
            .recommendations
            .iter()
            .find(|r| r.name == name)
            .unwrap()
    };

    let guess = by("node_modules");
    assert_eq!(guess.confidence, Confidence::Low);
    assert_eq!(guess.action, Action::Review, "no delete on a guess");
    assert_eq!(guess.risk, Risk::Low, "and not called safe");

    let inferred = by("setup.iso");
    assert_eq!(inferred.action, Action::Delete);
    assert_eq!(inferred.risk, Risk::Low, "only a sure answer may say safe");

    let sure = by("clip.mkv");
    assert_eq!((sure.action, sure.risk), (Action::Delete, Risk::Safe));

    // Only the deletions that survived count toward what can be freed.
    assert_eq!(advice.reclaimable_bytes, 2 * GIB + GIB);
}

#[test]
fn a_missing_confidence_reads_as_low() {
    let d = Digest::build(&sample(), &options());
    let nm = id_of(&d, &p(r"Users\me\web\node_modules"));
    let text = json!({ "summary": "s", "tips": [], "recommendations": [
        { "candidate": nm, "title": "t", "reason": "r", "category": "cache",
          "action": "delete", "risk": "safe", "how_to": "" }
    ]});
    let advice = response::parse(&text.to_string(), &d).unwrap();
    let rec = &advice.recommendations[0];
    assert_eq!(rec.confidence, Confidence::Low);
    assert_eq!(rec.action, Action::Review);
}

#[test]
fn folders_say_what_they_hold_and_name_their_biggest_entries() {
    let tree = build(
        r"C:\",
        vec![D(
            "Users",
            vec![D(
                "me",
                vec![D(
                    "Downloads",
                    vec![
                        F("movie.mkv", 3 * GIB),
                        F("setup.iso", GIB),
                        F("notes.txt", 10 * MIB),
                    ],
                )],
            )],
        )],
    );
    let d = Digest::build(&tree, &options());
    let dl = &d.candidates[id_of(&d, &p(r"Users\me\Downloads"))];
    assert_eq!(dl.contents[0].0, "video");
    assert!(
        (74..=75).contains(&dl.contents[0].1),
        "3 of about 4 GiB: {:?}",
        dl.contents
    );
    assert_eq!(dl.contents[1].0, "disk");
    let names: Vec<&str> = dl.inside.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        ["movie.mkv", "setup.iso"],
        "biggest first; a 10 MiB note is under 1% of the folder"
    );

    let v: Value = serde_json::from_str(&d.payload()).unwrap();
    assert_eq!(v["by_kind"]["video"], 3 * GIB);
    let entry = v["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["path"].as_str().unwrap().ends_with("Downloads"))
        .unwrap();
    assert_eq!(entry["contents"]["video"], dl.contents[0].1);
    assert_eq!(entry["largest_inside"][0]["name"], "movie.mkv");
    assert_eq!(entry["largest_inside"][0]["bytes"], 3 * GIB);
    // Files carry no folder-only fields.
    let file = v["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "file")
        .unwrap();
    assert!(file.get("contents").is_none() && file.get("largest_inside").is_none());
}

#[test]
fn inside_names_are_redacted_like_paths() {
    let tree = build(
        r"C:\",
        vec![D(
            "Mail",
            vec![F("someone@example.com.ost", 2 * GIB), F("other.iso", GIB)],
        )],
    );
    let d = Digest::build(&tree, &options());
    let text = d.payload();
    assert!(!text.contains("someone@"), "{text}");
    assert!(text.contains("<email>.ost"));
}

#[test]
fn files_with_the_same_name_and_size_are_grouped_as_possible_copies() {
    let tree = build(
        r"C:\",
        vec![
            D(
                "Users",
                vec![D(
                    "me",
                    vec![
                        D("Downloads", vec![F("Setup.iso", 2 * GIB)]),
                        D("Desktop", vec![F("setup.iso", 2 * GIB)]),
                        D("Old", vec![F("setup.iso", 3 * GIB)]),
                    ],
                )],
            ),
            // Identical files under the operating system are on purpose.
            D(
                "Windows",
                vec![
                    D("a", vec![F("x.bin", 100 * MIB)]),
                    D("b", vec![F("x.bin", 100 * MIB)]),
                ],
            ),
        ],
    );
    let d = Digest::build(&tree, &options());
    let group = |path: &str| d.candidates[id_of(&d, path)].duplicate_group;
    let a = group(&p(r"Users\me\Downloads\Setup.iso"));
    assert!(a.is_some(), "matched case-blind");
    assert_eq!(a, group(&p(r"Users\me\Desktop\setup.iso")));
    assert_eq!(group(&p(r"Users\me\Old\setup.iso")), None, "another size");
    assert_eq!(group(&p(r"Windows\a\x.bin")), None, "protected");
    assert!(
        d.candidates[id_of(&d, &p(r"Users\me\Desktop\setup.iso"))]
            .why
            .iter()
            .any(|w| w.contains("possible duplicate"))
    );
    let v: Value = serde_json::from_str(&d.payload()).unwrap();
    let grouped = v["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c.get("duplicate_group").is_some())
        .count();
    assert_eq!(grouped, 2);
}

#[test]
fn deleting_every_copy_of_a_file_keeps_the_last_one() {
    let tree = build(
        r"C:\",
        vec![D(
            "Users",
            vec![D(
                "me",
                vec![
                    D("Downloads", vec![F("setup.iso", 2 * GIB)]),
                    D("Desktop", vec![F("setup.iso", 2 * GIB)]),
                ],
            )],
        )],
    );
    let d = Digest::build(&tree, &options());
    let downloads = id_of(&d, &p(r"Users\me\Downloads\setup.iso"));
    let desktop = id_of(&d, &p(r"Users\me\Desktop\setup.iso"));

    let advice = response::parse(
        &answer(
            &d,
            &[
                (downloads, "delete", "low", "high"),
                (desktop, "delete", "low", "high"),
            ],
        )
        .to_string(),
        &d,
    )
    .unwrap();
    let actions: Vec<Action> = advice.recommendations.iter().map(|r| r.action).collect();
    assert_eq!(actions, [Action::Delete, Action::Review]);
    assert!(
        advice.recommendations[1]
            .how_to
            .as_deref()
            .unwrap()
            .contains("Keep this copy")
    );
    assert_eq!(
        advice.reclaimable_bytes,
        2 * GIB,
        "one copy is freed, not two"
    );

    // Recommending one copy is left alone.
    let one = response::parse(
        &answer(&d, &[(downloads, "delete", "low", "high")]).to_string(),
        &d,
    )
    .unwrap();
    assert_eq!(one.recommendations[0].action, Action::Delete);
}

/// A one-shot HTTP server on loopback: answers the next request with `status`
/// and `body`, and hands back the request it saw.
fn mock(status: u16, body: String) -> (String, mpsc::Receiver<(String, Value)>) {
    mock_each(vec![(status, body)])
}

/// The same for several requests, answered in turn.
fn mock_each(replies: Vec<(u16, String)>) -> (String, mpsc::Receiver<(String, Value)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for (status, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head_end, len) = loop {
                let n = stream.read(&mut chunk).unwrap();
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    break (pos + 4, len);
                }
            };
            while buf.len() < head_end + len {
                let n = stream.read(&mut chunk).unwrap();
                buf.extend_from_slice(&chunk[..n]);
            }
            let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
            let sent =
                serde_json::from_slice(&buf[head_end..head_end + len]).unwrap_or(Value::Null);
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
            let _ = tx.send((head, sent));
        }
    });
    (base, rx)
}

fn completion(content: &Value) -> String {
    json!({
        "model": "google/gemini-3.6-flash",
        "choices": [{ "message": { "content": content.to_string() }, "finish_reason": "stop" }],
        "usage": { "prompt_tokens": 1200, "completion_tokens": 400, "cost": 0.0021 }
    })
    .to_string()
}

#[test]
fn analyze_round_trip_against_a_mock() {
    let d = Digest::build(&sample(), &options());
    let (base, seen) = mock(200, completion(&advice_json(&d)));
    let client = Client::with_base(&base, "sk-or-v1-secret").unwrap();

    let out = analyze(&client, &d, "google/gemini-3.6-flash", None).unwrap();
    assert!(!out.partial);
    assert_eq!(out.advice.recommendations.len(), 4);
    assert_eq!(out.candidates, d.candidates.len());
    let usage = out.usage.unwrap();
    assert_eq!(
        (usage.prompt_tokens, usage.completion_tokens, usage.cost),
        (1200, 400, Some(0.0021))
    );

    let (head, sent) = seen.recv().unwrap();
    assert!(head.starts_with("POST /api/v1/chat/completions"));
    assert!(
        head.to_lowercase()
            .contains("authorization: bearer sk-or-v1-secret")
    );
    assert_eq!(sent["model"], "google/gemini-3.6-flash");
    assert_eq!(sent["provider"]["data_collection"], "deny");
    assert_eq!(sent["response_format"]["type"], "json_schema");
    assert_eq!(sent["messages"][0]["content"], prompt::SYSTEM);
    // What was sent is exactly the payload the consent dialog previews.
    assert_eq!(sent["messages"][1]["content"], d.payload());
    let user_text = sent["messages"][1]["content"].as_str().unwrap();
    assert!(!user_text.contains(r"\me\") && !user_text.contains("/me/"));
}

/// An answer that hit the output limit after `content`.
fn cut_off(content: &str) -> String {
    json!({
        "choices": [{ "message": { "content": content }, "finish_reason": "length" }],
        "usage": { "prompt_tokens": 1000, "completion_tokens": 32000, "cost": 0.24 }
    })
    .to_string()
}

#[test]
fn an_answer_that_is_cut_off_gets_more_room_once() {
    let d = Digest::build(&sample(), &options());
    // Cut off while still thinking, then answered.
    let (base, seen) = mock_each(vec![
        (200, cut_off("")),
        (200, completion(&advice_json(&d))),
    ]);
    let client = Client::with_base(&base, "k").unwrap();
    let out = analyze(&client, &d, "m/x", None).unwrap();
    assert!(!out.partial);
    let usage = out.usage.unwrap();
    assert_eq!(usage.completion_tokens, 32400);
    assert!((usage.cost.unwrap() - 0.2421).abs() < 1e-9, "both are paid");
    let first = seen.recv().unwrap().1["max_tokens"].as_u64().unwrap();
    assert!(seen.recv().unwrap().1["max_tokens"].as_u64().unwrap() > first);
}

#[test]
fn what_is_whole_of_a_cut_off_answer_is_used() {
    let d = Digest::build(&sample(), &options());
    let whole = advice_json(&d).to_string();
    let cut = &whole[..whole.rfind("\"candidate\"").unwrap()];
    let expected = whole.matches("\"candidate\"").count() - 1;

    // Twice cut off, or the second attempt failing: the finished part counts.
    for second in [(200, cut_off(cut)), (402, "{}".to_string())] {
        let (base, _seen) = mock_each(vec![(200, cut_off(cut)), second]);
        let client = Client::with_base(&base, "k").unwrap();
        let out = analyze(&client, &d, "m/x", None).unwrap();
        assert!(out.partial);
        assert!(!out.advice.recommendations.is_empty());
        assert!(out.advice.recommendations.len() <= expected);
    }

    let (base, _seen) = mock_each(vec![(200, cut_off("")), (200, cut_off(""))]);
    let client = Client::with_base(&base, "k").unwrap();
    let err = analyze(&client, &d, "m/x", None).unwrap_err();
    assert!(matches!(&err, Error::Incomplete(m) if m.contains("Settings")));
}

#[test]
fn api_failures_become_readable_errors_that_never_contain_the_key() {
    let d = Digest::build(&sample(), &options());
    type Case = (u16, &'static str, fn(&Error) -> bool);
    let cases: [Case; 4] = [
        (
            401,
            r#"{"error":{"code":401,"message":"User not found."}}"#,
            |e| matches!(e, Error::Unauthorized),
        ),
        (
            402,
            r#"{"error":{"code":402,"message":"Insufficient credits"}}"#,
            |e| matches!(e, Error::OutOfCredits),
        ),
        (
            404,
            r#"{"error":{"code":404,"message":"No endpoints found matching your data policy"}}"#,
            |e| matches!(e, Error::NoProvider(_)),
        ),
        (503, "upstream connect error", |e| {
            matches!(e, Error::NoProvider(_))
        }),
    ];
    for (status, body, check) in cases {
        let (base, _seen) = mock(status, body.to_string());
        let client = Client::with_base(&base, "sk-or-v1-secret").unwrap();
        let err = analyze(&client, &d, "some/model", None).unwrap_err();
        assert!(check(&err), "{status}: {err:?}");
        assert!(!err.to_string().contains("sk-or-v1-secret"));
    }
}

#[test]
fn nothing_is_sent_when_there_is_nothing_to_advise_on() {
    let tiny = build("/tmp", vec![F("a.txt", 10), D("b", vec![F("c.txt", 20)])]);
    let d = Digest::build(&tiny, &Options::default());
    assert!(d.candidates.is_empty());
    // Port 9 is closed: reaching it would be a network error, not this one.
    let client = Client::with_base("http://127.0.0.1:9/api", "k").unwrap();
    assert!(matches!(
        analyze(&client, &d, "m", None),
        Err(Error::NothingToAdvise)
    ));
}

#[test]
fn an_unreachable_server_is_a_network_error() {
    let client = Client::with_base("http://127.0.0.1:9/api", "k").unwrap();
    let err = client.key_info().unwrap_err();
    assert!(err.is_network(), "{err:?}");
}
