//! Sending a file or folder to the desktop's recycle bin.
//!
//! QuickSpace never unlinks anything: every deletion goes somewhere the user
//! can get it back from. A platform with no recycle bin gets an error, not a
//! permanent delete.

use std::io;
use std::path::Path;

/// Moves `path` to the recycle bin, with its contents if it is a folder.
///
/// Returns [`io::ErrorKind::Unsupported`] if the desktop has no recycle bin
/// to move it to; nothing is deleted in that case.
pub fn send(path: &Path) -> io::Result<()> {
    platform(path)
}

#[cfg(windows)]
fn platform(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };

    // SHFileOperation takes a list of paths: each NUL-terminated, the list
    // itself ended by a second NUL.
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains a NUL",
        ));
    }
    wide.push(0);
    wide.push(0);

    // The shell APIs want COM on the calling thread. This runs on a blocking
    // worker, so it may be the first to ask; balanced below either way.
    let com = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: wide.as_ptr(),
        pTo: std::ptr::null(),
        // ALLOWUNDO is what makes this the recycle bin and not an unlink.
        // The others suppress the shell's own prompts and progress UI: the
        // app has already asked, showing the full path.
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: `op` is fully initialised and `pFrom` points at the
    // double-NUL-terminated buffer above, which outlives the call.
    let code = unsafe { SHFileOperationW(&mut op) };
    if com >= 0 {
        unsafe { CoUninitialize() };
    }

    if code != 0 {
        // These are SHFileOperation's own codes, not Win32 error codes, so
        // `io::Error::from_raw_os_error` would name the wrong thing.
        return Err(io::Error::other(format!(
            "the shell could not recycle it (code 0x{code:x})"
        )));
    }
    if op.fAnyOperationsAborted != 0 {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "the deletion was cancelled",
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn platform(path: &Path) -> io::Result<()> {
    // Finder's own "delete" is the trash, and it records the item's original
    // location so "Put Back" works.
    let script = format!(
        "tell application \"Finder\" to delete POSIX file {}",
        applescript_string(&path.to_string_lossy())
    );
    run(std::process::Command::new("osascript")
        .arg("-e")
        .arg(script))
}

/// Quotes a string for AppleScript, escaping backslashes and quotes.
#[cfg(target_os = "macos")]
fn applescript_string(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn platform(path: &Path) -> io::Result<()> {
    // `gio trash` implements the freedesktop trash spec, including the
    // restore info. It ships with GLib, so it is present on most desktops.
    match run(std::process::Command::new("gio").arg("trash").arg(path)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no recycle bin available: install glib's `gio` to delete from QuickSpace",
        )),
        other => other,
    }
}

#[cfg(unix)]
fn run(command: &mut std::process::Command) -> io::Result<()> {
    let out = command.output()?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    let why = why.trim();
    Err(io::Error::other(if why.is_empty() {
        "the desktop could not move it to the recycle bin".to_string()
    } else {
        why.to_string()
    }))
}
