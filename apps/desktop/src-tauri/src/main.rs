//! QuickSpace desktop app.
//!
//! The scanned tree lives here and never crosses IPC. The webview asks for a
//! view (a folder and its viewport size) and gets back a [`qs_view`] frame:
//! the nested layout of that folder, sized to the screen, not to the tree.
//!
//! - `scan` streams a frame of the partial tree about 10 times a second, so
//!   the treemap grows while the walk runs, and resolves when it's done.
//!   A whole NTFS drive is read from its MFT instead when the app runs as
//!   administrator; frames and the result say which scanner ran and why
//!   ([`EngineInfo`]), and the footer shows it.
//! - `layout` answers from the finished tree: drilling into a folder, going
//!   back up and resizing are a layout of an in-memory subtree, no disk I/O.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use qs_model::{Kind, NodeId, ROOT, Tree};
use qs_scan::{Engine, Method, ScanOptions, ScanStats};
use qs_view::View;
use serde::{Deserialize, Serialize};
use tauri::ipc::{Channel, InvokeResponseBody, Response};
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
struct Session(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// Bumped by every scan, so a superseded scan never installs its tree.
    generation: u64,
    /// The last finished scan.
    tree: Option<Arc<Tree>>,
    scan: Option<Running>,
}

struct Running {
    cancel: Arc<AtomicBool>,
    /// The view progress frames lay out; `layout` updates it mid-scan.
    view: Arc<Mutex<View>>,
}

#[derive(Clone, Copy, Deserialize)]
struct ViewArg {
    folder: NodeId,
    width: f64,
    height: f64,
}

impl From<ViewArg> for View {
    fn from(v: ViewArg) -> View {
        View {
            folder: v.folder,
            width: v.width,
            height: v.height,
        }
    }
}

/// Which scanner ran, for the footer's indicator.
#[derive(Serialize)]
struct EngineInfo {
    /// `"mft"` or `"walk"`.
    method: &'static str,
    /// Why the walker ran instead of the MFT: a [`qs_scan::Fallback::code`].
    fallback: Option<&'static str>,
    /// The same, as a sentence.
    reason: Option<String>,
}

impl From<&Engine> for EngineInfo {
    fn from(engine: &Engine) -> EngineInfo {
        EngineInfo {
            method: match engine.method {
                Method::Mft => "mft",
                Method::Walk => "walk",
            },
            fallback: engine.fallback.as_ref().map(|f| f.code()),
            reason: engine.fallback.as_ref().map(|f| f.to_string()),
        }
    }
}

#[derive(Serialize)]
struct Progress {
    files: u64,
    dirs: u64,
    unreadable: u64,
    elapsed_ms: f64,
    /// 0 to 1 while reading an MFT; absent while walking.
    #[serde(skip_serializing_if = "Option::is_none")]
    fraction: Option<f32>,
    engine: EngineInfo,
}

#[derive(Serialize)]
struct Summary {
    files: u64,
    dirs: u64,
    unreadable: u64,
    elapsed_ms: f64,
    nodes: usize,
    tree_bytes: usize,
    engine: EngineInfo,
}

/// Falls back to the root for folders that don't exist in `tree` (a view
/// left over from an earlier scan).
fn checked(tree: &Tree, view: View) -> View {
    let ok = (view.folder as usize) < tree.len() && tree.node(view.folder).kind() == Kind::Dir;
    if ok {
        view
    } else {
        View {
            folder: ROOT,
            ..view
        }
    }
}

fn progress_json(stats: &ScanStats, engine: &Engine) -> String {
    let progress = Progress {
        files: stats.files,
        dirs: stats.dirs,
        unreadable: stats.unreadable_dirs,
        elapsed_ms: stats.elapsed.as_secs_f64() * 1e3,
        fraction: stats.fraction,
        engine: engine.into(),
    };
    format!("\"scan\":{}", serde_json::to_string(&progress).unwrap())
}

/// Scans `path`, sending a frame of `view` over `on_frame` at every progress
/// report. Resolves with totals once the tree is ready for `layout`; rejects
/// with "cancelled" if stopped or replaced by another scan.
#[tauri::command]
async fn scan(
    path: String,
    view: ViewArg,
    on_frame: Channel<InvokeResponseBody>,
    session: State<'_, Session>,
) -> Result<Summary, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let shared_view = Arc::new(Mutex::new(View::from(view)));
    let generation = {
        let mut inner = session.0.lock().unwrap();
        if let Some(old) = inner.scan.take() {
            old.cancel.store(true, Ordering::Relaxed);
        }
        // Free the old tree before the new one grows.
        inner.tree = None;
        inner.generation += 1;
        inner.scan = Some(Running {
            cancel: cancel.clone(),
            view: shared_view.clone(),
        });
        inner.generation
    };

    let options = ScanOptions {
        cancel: Some(cancel),
        ..Default::default()
    };
    let result = tauri::async_runtime::spawn_blocking(move || {
        qs_scan::scan(Path::new(&path), &options, |tree, stats, engine| {
            let view = checked(tree, *shared_view.lock().unwrap());
            let frame = qs_view::frame(tree, view, &progress_json(stats, engine));
            // Fails only if the webview is gone.
            let _ = on_frame.send(InvokeResponseBody::Raw(frame));
        })
    })
    .await
    .map_err(|e| e.to_string())?;

    let mut inner = session.0.lock().unwrap();
    let current = inner.generation == generation;
    if current {
        inner.scan = None;
    }
    let scan = match result {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err("cancelled".into()),
        Err(e) => return Err(e.to_string()),
        Ok(_) if !current => return Err("cancelled".into()),
        Ok(scan) => scan,
    };
    let summary = Summary {
        files: scan.stats.files,
        dirs: scan.stats.dirs,
        unreadable: scan.stats.unreadable_dirs,
        elapsed_ms: scan.stats.elapsed.as_secs_f64() * 1e3,
        nodes: scan.tree.len(),
        tree_bytes: scan.tree.heap_bytes(),
        engine: (&scan.engine).into(),
    };
    inner.tree = Some(Arc::new(scan.tree));
    Ok(summary)
}

/// A frame of `view` from the finished tree. While a scan runs, it retargets
/// the scan's progress frames instead and returns an empty body.
#[tauri::command]
async fn layout(view: ViewArg, session: State<'_, Session>) -> Result<Response, String> {
    let tree = {
        let inner = session.0.lock().unwrap();
        if let Some(running) = &inner.scan {
            *running.view.lock().unwrap() = view.into();
            return Ok(Response::new(Vec::new()));
        }
        inner.tree.clone().ok_or("nothing scanned yet")?
    };
    let frame = qs_view::frame(&tree, checked(&tree, view.into()), "");
    Ok(Response::new(frame))
}

#[tauri::command]
fn cancel_scan(session: State<'_, Session>) {
    if let Some(running) = &session.0.lock().unwrap().scan {
        running.cancel.store(true, Ordering::Relaxed);
    }
}

#[tauri::command]
async fn pick_folder(window: WebviewWindow) -> Option<String> {
    window
        .dialog()
        .file()
        .set_title("Choose a folder to scan")
        .set_parent(&window)
        .blocking_pick_folder()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.display().to_string())
}

/// Folder to scan at launch, from the command line.
#[tauri::command]
fn startup_path() -> Option<String> {
    std::env::args_os()
        .nth(1)
        .map(|arg| arg.to_string_lossy().into_owned())
}

/// Suggestions for the start screen: the home folder and every drive or root.
#[tauri::command]
fn places() -> Vec<String> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        out.push(home.to_string_lossy().into_owned());
    }
    #[cfg(windows)]
    {
        // A bitmask of drive letters; doesn't touch the drives themselves,
        // so disconnected network drives can't stall it.
        let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
        out.extend(
            (0..26)
                .filter(|bit| mask & (1 << bit) != 0)
                .map(|bit| format!("{}:\\", (b'A' + bit as u8) as char)),
        );
    }
    #[cfg(not(windows))]
    out.push("/".into());
    out
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Session::default())
        .invoke_handler(tauri::generate_handler![
            scan,
            layout,
            cancel_scan,
            pick_folder,
            startup_path,
            places
        ])
        .run(tauri::generate_context!())
        .expect("error while running QuickSpace");
}
