//! Reading a mounted NTFS volume on Windows.
//!
//! The volume device (`\\.\C:` or `\\?\Volume{GUID}`) only grants read access
//! to administrators, so [`Volume::open`] fails with "Access is denied" in a
//! process that isn't elevated. Reads bypass the file cache
//! (`FILE_FLAG_NO_BUFFERING`): the MFT is read once, front to back, and
//! caching gigabytes of it would only push other programs' data out of RAM.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_NO_BUFFERING, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER};

use crate::io::{ALIGN, AlignedBuf, ReadAt, read_full};
use crate::mft::{Geometry, invalid};

pub struct Volume {
    file: File,
    data: NTFS_VOLUME_DATA_BUFFER,
}

impl Volume {
    /// Opens a volume device such as `\\.\C:` or `\\?\Volume{GUID}` (no
    /// trailing backslash) and checks that it's NTFS.
    pub fn open(device: &Path) -> io::Result<Volume> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(device)?;
        // SAFETY: plain-old-data out-parameter.
        let mut data: NTFS_VOLUME_DATA_BUFFER = unsafe { std::mem::zeroed() };
        let mut returned = 0u32;
        // SAFETY: `data` is writable for the size passed; the handle is open.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle() as HANDLE,
                FSCTL_GET_NTFS_VOLUME_DATA,
                ptr::null(),
                0,
                (&raw mut data).cast(),
                size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            // Fails with ERROR_INVALID_PARAMETER on anything but NTFS.
            return Err(io::Error::last_os_error());
        }
        if (returned as usize) < size_of::<NTFS_VOLUME_DATA_BUFFER>() {
            return Err(invalid("short NTFS volume data"));
        }
        let sector = data.BytesPerSector as usize;
        if !sector.is_power_of_two() || sector > ALIGN {
            return Err(invalid("unsupported sector size"));
        }
        Ok(Volume { file, data })
    }

    pub fn geometry(&self) -> io::Result<Geometry> {
        Geometry {
            cluster_size: self.data.BytesPerCluster as u64,
            record_size: self.data.BytesPerFileRecordSegment as u64,
            mft_lcn: u64::try_from(self.data.MftStartLcn)
                .map_err(|_| invalid("bad MFT location"))?,
        }
        .validated()
    }

    fn sector(&self) -> u64 {
        self.data.BytesPerSector as u64
    }
}

impl ReadAt for Volume {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        let sector = self.sector();
        let aligned = offset % sector == 0
            && buf.len() as u64 % sector == 0
            && buf.as_ptr() as usize % ALIGN == 0;
        if aligned {
            return read_full(|b, o| self.file.seek_read(b, o), buf, offset);
        }
        // Unbuffered I/O needs whole sectors in aligned memory: bounce.
        let start = offset / sector * sector;
        let end = (offset + buf.len() as u64).next_multiple_of(sector);
        let mut bounce = AlignedBuf::new((end - start) as usize);
        read_full(|b, o| self.file.seek_read(b, o), &mut bounce, start)?;
        let skip = (offset - start) as usize;
        buf.copy_from_slice(&bounce[skip..skip + buf.len()]);
        Ok(())
    }
}
