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
//!
//! Commands that name a file on disk ([`reveal`]) take a node id, not a path,
//! and derive the path from the tree. The webview only ever sees the lossy
//! rendering of a name, so a path that came back from it could point at the
//! wrong file; a node id can't.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod trash;

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use qs_model::{Kind, NodeId, ROOT, Tree};
use qs_scan::{Engine, Method, ScanOptions, ScanStats};
use qs_view::View;
use serde::{Deserialize, Serialize};
use tauri::ipc::{Channel, InvokeBody, InvokeResponseBody, Request, Response};
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
struct Session(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// Bumped by every scan, so a superseded scan never installs its tree.
    generation: u64,
    /// The last finished scan. Behind a lock because a deletion edits it in
    /// place while layouts read it.
    tree: Option<Arc<RwLock<Tree>>>,
    scan: Option<Running>,
    /// The folder last laid out, so an export can name itself after it.
    folder: NodeId,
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
    max_depth: Option<u8>,
}

impl From<ViewArg> for View {
    fn from(v: ViewArg) -> View {
        View {
            folder: v.folder,
            width: v.width,
            height: v.height,
            max_depth: v.max_depth,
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
        inner.folder = ROOT;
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
    inner.tree = Some(Arc::new(RwLock::new(scan.tree)));
    Ok(summary)
}

/// A frame of `view` from the finished tree. While a scan runs, it retargets
/// the scan's progress frames instead and returns an empty body.
#[tauri::command]
async fn layout(view: ViewArg, session: State<'_, Session>) -> Result<Response, String> {
    let tree = {
        let mut inner = session.0.lock().unwrap();
        inner.folder = view.folder;
        if let Some(running) = &inner.scan {
            *running.view.lock().unwrap() = view.into();
            return Ok(Response::new(Vec::new()));
        }
        inner.tree.clone().ok_or("nothing scanned yet")?
    };
    let tree = tree.read().unwrap();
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

/// Writes the PNG in the request body to a file the user picks, suggesting a
/// name made from the folder on screen. Gives back the path written, or `None`
/// if the dialog was dismissed.
///
/// The image arrives as a raw body rather than a JSON argument, so a
/// multi-megabyte screenshot doesn't go through the IPC as a number array.
#[tauri::command]
async fn export_png(
    request: Request<'_>,
    window: WebviewWindow,
    session: State<'_, Session>,
) -> Result<Option<String>, String> {
    let InvokeBody::Raw(png) = request.body() else {
        return Err("the image is missing".into());
    };
    let name = {
        let inner = session.0.lock().unwrap();
        let tree = inner.tree.as_ref().ok_or("nothing scanned yet")?;
        image_name(&tree.read().unwrap(), inner.folder)
    };
    let picked = window
        .dialog()
        .file()
        .set_title("Save the treemap as an image")
        .set_parent(&window)
        .set_file_name(name)
        .add_filter("PNG image", &["png"])
        .blocking_save_file()
        .and_then(|p| p.into_path().ok());
    let Some(path) = picked else {
        return Ok(None);
    };
    std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Some(path.display().to_string()))
}

/// Suggested file name for an export, e.g. `QuickSpace C Users Pictures.png`.
/// Everything a file system might object to becomes a space.
fn image_name(tree: &Tree, folder: NodeId) -> String {
    let folder = if (folder as usize) < tree.len() {
        folder
    } else {
        ROOT
    };
    let cleaned: String = tree
        .path_lossy(folder)
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let mut name = String::from("QuickSpace");
    for word in cleaned.split_whitespace() {
        // Paths get long; the tail is the part worth keeping in a file name.
        if name.len() + word.len() > 60 {
            name.clear();
            name.push_str("QuickSpace");
        }
        name.push(' ');
        name.push_str(word);
    }
    name.push_str(".png");
    name
}

/// Opens the desktop's file manager with the item selected. Read-only: it
/// shows the file, and changes nothing.
#[tauri::command]
async fn reveal(node: NodeId, session: State<'_, Session>) -> Result<(), String> {
    let path = {
        let inner = session.0.lock().unwrap();
        let tree = inner.tree.as_ref().ok_or("nothing scanned yet")?;
        let tree = tree.read().unwrap();
        if node as usize >= tree.len() {
            return Err("no such item".into());
        }
        tree.os_path(node)
    };
    // The scan is a snapshot; the item may have been moved or deleted since.
    if !path.exists() {
        return Err(format!("{} is no longer there", path.display()));
    }
    tauri::async_runtime::spawn_blocking(move || show_in_file_manager(&path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// What a deletion freed, so the UI can say so.
#[derive(Serialize)]
struct Deleted {
    path: String,
    /// Size on disk of what went, from the scan.
    size: u64,
    /// The folder to show next: the item's parent, if the view was inside it.
    parent: NodeId,
}

/// Moves `node` to the recycle bin, then takes it out of the in-memory tree
/// so the treemap reflects the deletion without a rescan.
///
/// Never deletes permanently ([`trash::send`]), and never deletes the scan
/// root. The confirmation, with the full path, has already happened in the UI;
/// this checks that the path still exists and still says what the UI showed.
#[tauri::command]
async fn delete_to_trash(
    node: NodeId,
    session: State<'_, Session>,
) -> Result<Deleted, String> {
    if node == ROOT {
        return Err("the scanned folder itself can't be deleted from here".into());
    }
    let (tree, path, size, parent) = {
        let inner = session.0.lock().unwrap();
        let tree = inner.tree.clone().ok_or("nothing scanned yet")?;
        let guard = tree.read().unwrap();
        if node as usize >= guard.len() {
            return Err("no such item".into());
        }
        let n = guard.node(node);
        let parent = guard.parent(node).unwrap_or(ROOT);
        let (path, size) = (guard.os_path(node), n.alloc());
        drop(guard);
        (tree, path, size, parent)
    };
    // The scan is a snapshot; say so rather than deleting something else.
    if !path.exists() {
        return Err(format!("{} is no longer there", path.display()));
    }

    let moved = path.clone();
    tauri::async_runtime::spawn_blocking(move || trash::send(&moved))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{}: {e}", path.display()))?;

    tree.write().unwrap().remove(node);
    Ok(Deleted {
        path: path.display().to_string(),
        size,
        parent,
    })
}

/// What to call the file manager in the menu.
#[tauri::command]
fn file_manager() -> &'static str {
    if cfg!(windows) {
        "File Explorer"
    } else if cfg!(target_os = "macos") {
        "Finder"
    } else {
        "file manager"
    }
}

#[cfg(windows)]
fn show_in_file_manager(path: &Path) -> io::Result<()> {
    use std::ffi::OsString;
    use std::os::windows::process::CommandExt;
    // Explorer parses its own command line, so the argument goes through
    // unescaped; as an OsString it keeps names that aren't valid Unicode.
    // Windows paths can't contain a quote, so the quoting is unambiguous.
    let mut arg = OsString::from("/select,\"");
    arg.push(path);
    arg.push("\"");
    // It exits 1 even when it worked, so the status is not worth waiting for.
    std::process::Command::new("explorer.exe").raw_arg(arg).spawn()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn show_in_file_manager(path: &Path) -> io::Result<()> {
    std::process::Command::new("open").arg("-R").arg(path).spawn()?;
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn show_in_file_manager(path: &Path) -> io::Result<()> {
    // Selecting the item needs the freedesktop file-manager interface, which
    // not every desktop provides; without it, open the folder that holds it.
    let selected = std::process::Command::new("dbus-send")
        .args([
            "--session",
            "--dest=org.freedesktop.FileManager1",
            "--type=method_call",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("array:string:file://{}", path.display()))
        .arg("string:")
        .status()
        .is_ok_and(|s| s.success());
    if !selected {
        let folder = path.parent().unwrap_or(path);
        std::process::Command::new("xdg-open").arg(folder).spawn()?;
    }
    Ok(())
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
            export_png,
            reveal,
            delete_to_trash,
            file_manager,
            pick_folder,
            startup_path,
            places
        ])
        .run(tauri::generate_context!())
        .expect("error while running QuickSpace");
}
