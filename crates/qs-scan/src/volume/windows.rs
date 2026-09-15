//! Windows: is the target a whole, local, NTFS volume, and are we elevated?

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE};

use crate::select::Fallback;

/// A volume the MFT scanner can read.
pub(crate) struct NtfsVolume {
    /// `\\?\Volume{GUID}`, without the trailing backslash, which would name
    /// the root folder instead of the volume device.
    pub device: PathBuf,
}

/// Checks everything that can be checked without opening the volume device,
/// in the order that gives the most useful reason when one fails.
pub(crate) fn probe(path: &Path) -> Result<NtfsVolume, Fallback> {
    let path = std::path::absolute(path).map_err(|_| Fallback::NotVolumeRoot)?;
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.last() != Some(&(b'\\' as u16)) {
        wide.push(b'\\' as u16);
    }
    let target = wide.clone();
    wide.push(0);

    // The mount point containing the path: "C:\" for "C:\Users", or a
    // folder a volume is mounted on. A subst drive's root isn't one.
    let mut mount = vec![0u16; wide.len().max(261)];
    // SAFETY: `wide` is NUL-terminated; `mount` is writable for its length.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) } == 0 {
        return Err(Fallback::NotVolumeRoot);
    }
    let mount = until_nul(&mount);
    if !same_path(&mount, &target) {
        return Err(Fallback::NotVolumeRoot);
    }
    let mount: Vec<u16> = mount.iter().copied().chain([0]).collect();

    // SAFETY: `mount` is NUL-terminated.
    let drive_type = unsafe { GetDriveTypeW(mount.as_ptr()) };
    if ![DRIVE_FIXED, DRIVE_REMOVABLE, DRIVE_RAMDISK].contains(&drive_type) {
        return Err(Fallback::NotLocal);
    }

    let mut fs_name = [0u16; 32];
    // SAFETY: `mount` is NUL-terminated, `fs_name` writable for its length,
    // the other outputs are optional.
    let ok = unsafe {
        GetVolumeInformationW(
            mount.as_ptr(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return Err(Fallback::Failed(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let fs_name = String::from_utf16_lossy(&until_nul(&fs_name));
    if fs_name != "NTFS" {
        return Err(Fallback::NotNtfs(fs_name));
    }

    let mut guid = [0u16; 64];
    // SAFETY: `mount` ends in a backslash and NUL as the API requires; `guid` is writable.
    if unsafe {
        GetVolumeNameForVolumeMountPointW(mount.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
    } == 0
    {
        return Err(Fallback::NotVolumeRoot);
    }
    let mut device = until_nul(&guid);
    if device.last() == Some(&(b'\\' as u16)) {
        device.pop();
    }

    if !is_elevated() {
        return Err(Fallback::NotElevated);
    }
    Ok(NtfsVolume {
        device: OsString::from_wide(&device).into(),
    })
}

/// Whether the process token is elevated (a full administrator token).
pub(crate) fn is_elevated() -> bool {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the current-process pseudo-handle needs no closing; `token` is an out-parameter.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    // SAFETY: OpenProcessToken succeeded, so we own `token`.
    let _token = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut len = 0u32;
    // SAFETY: `elevation` is writable for the size passed.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    ok != 0 && elevation.TokenIsElevated != 0
}

fn until_nul(wide: &[u16]) -> Vec<u16> {
    wide.iter().copied().take_while(|&c| c != 0).collect()
}

/// Case-insensitive comparison that ignores a `\\?\` prefix on either side.
fn same_path(a: &[u16], b: &[u16]) -> bool {
    let strip = |p: &[u16]| {
        let s = String::from_utf16_lossy(p);
        s.strip_prefix(r"\\?\")
            .map(str::to_owned)
            .unwrap_or(s)
            .to_lowercase()
    };
    strip(a) == strip(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_not_a_volume_root() {
        let dir = std::env::temp_dir();
        assert!(matches!(probe(&dir), Err(Fallback::NotVolumeRoot)));
    }

    #[test]
    fn the_system_drive_needs_elevation() {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()) + "\\";
        match probe(Path::new(&drive)) {
            Ok(volume) => {
                assert!(is_elevated());
                assert!(volume.device.to_string_lossy().starts_with(r"\\?\Volume{"));
            }
            Err(Fallback::NotElevated) => assert!(!is_elevated()),
            // Not NTFS or otherwise unusual: nothing to check here.
            Err(other) => eprintln!("skipped: {other}"),
        }
    }
}
