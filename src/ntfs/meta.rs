use std::ffi::{c_void, OsStr};
use std::mem::size_of;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileIdType, FileNameInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, OpenFileById,
    BY_HANDLE_FILE_INFORMATION,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use super::error::NtfsError;
use super::handle::OwnedHandle;
use super::to_wide_nul;

/// Size and last-write time of one entry. `mtime` is a FILETIME (100 ns ticks since 1601, UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileMeta {
    pub size: u64,
    pub mtime: i64,
}

/// A source of size and timestamps by file reference number.
///
/// The current source opens each file by ID. A later source can parse `$MFT` records
/// (`$STANDARD_INFORMATION`, `$FILE_NAME`, `$DATA`) behind the same trait.
pub trait MetadataSource: Sync {
    /// Returns `None` when the entry cannot be read (deleted, access denied).
    fn fetch(&self, file_id: u64) -> Option<FileMeta>;
}

pub(crate) fn filetime_to_i64(ft: FILETIME) -> i64 {
    (i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime)
}

fn read_info(handle: HANDLE) -> Result<BY_HANDLE_FILE_INFORMATION, windows::core::Error> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is open for the call and `info` is a live, writable struct.
    unsafe { GetFileInformationByHandle(handle, &mut info) }?;
    Ok(info)
}

fn open_read_attributes(path_w: &[u16]) -> Result<HANDLE, windows::core::Error> {
    // SAFETY: `path_w` is NUL-terminated and lives for the call. The access is FILE_READ_ATTRIBUTES only.
    unsafe {
        CreateFileW(
            PCWSTR(path_w.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            HANDLE::default(),
        )
    }
}

/// Reads metadata with `OpenFileById` and `GetFileInformationByHandle`.
pub struct OpenByIdSource {
    hint: OwnedHandle,
    root: String,
}

impl OpenByIdSource {
    /// `volume_root` is a mount point such as `C:\`. Its handle is the volume hint for `OpenFileById`.
    pub fn new(volume_root: &str) -> Result<Self, NtfsError> {
        let w = to_wide_nul(OsStr::new(volume_root));
        let raw = open_read_attributes(&w).map_err(|e| NtfsError::win32("CreateFileW", volume_root, &e))?;
        let hint = OwnedHandle::new(raw)
            .ok_or_else(|| NtfsError::Unsupported { target: volume_root.to_string(), reason: "invalid root handle" })?;
        Ok(Self { hint, root: volume_root.to_string() })
    }

    fn open(&self, file_id: u64) -> Option<OwnedHandle> {
        let desc = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: file_id as i64 },
        };
        // SAFETY: `desc` is a live, initialized descriptor; the hint handle stays open while `self` lives.
        // FILE_READ_ATTRIBUTES does not need read access to the data and changes nothing.
        let raw = unsafe {
            OpenFileById(
                self.hint.raw(),
                &desc,
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
        }
        .ok()?;
        OwnedHandle::new(raw)
    }

    /// One current link of a file: the parent's file reference number and the name.
    /// Returns `None` when the file no longer exists or cannot be opened.
    pub fn current_link(&self, file_id: u64) -> Option<(u64, String)> {
        let handle = self.open(file_id)?;
        // FILE_NAME_INFO: a u32 length in bytes, then UTF-16 units. u32 storage gives the alignment.
        let mut buf = vec![0u32; 1 + 32_768 / 2 + 1];
        // SAFETY: `handle` is open; `buf` is a live, 4-byte aligned, writable buffer of the size passed.
        unsafe {
            GetFileInformationByHandleEx(
                handle.raw(),
                FileNameInfo,
                buf.as_mut_ptr().cast::<c_void>(),
                (buf.len() * size_of::<u32>()) as u32,
            )
        }
        .ok()?;
        let units = (buf[0] as usize / 2).min((buf.len() - 1) * 2);
        let wide: Vec<u16> = buf[1..]
            .iter()
            .flat_map(|w| [(*w & 0xFFFF) as u16, (*w >> 16) as u16])
            .take(units)
            .collect();
        // The name is relative to the volume root, for example `\dir\file.txt`.
        let rel = String::from_utf16_lossy(&wide);
        let rel = rel.trim_start_matches('\\');
        let (dir, name) = rel.rsplit_once('\\').unwrap_or(("", rel));
        if name.is_empty() {
            return None;
        }
        // The `\\?\` prefix allows parent paths longer than MAX_PATH and keeps names with
        // trailing dots or spaces as they are. `locate` only accepts drive-letter roots.
        let parent_path = format!(r"\\?\{}{dir}", self.root);
        let parent = file_id_of_path(Path::new(&parent_path)).ok()?;
        Some((parent, name.to_string()))
    }
}

impl MetadataSource for OpenByIdSource {
    fn fetch(&self, file_id: u64) -> Option<FileMeta> {
        let handle = self.open(file_id)?;
        let info = read_info(handle.raw()).ok()?;
        Some(FileMeta {
            size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
            mtime: filetime_to_i64(info.ftLastWriteTime),
        })
    }
}

/// Opens `path` with `FILE_READ_ATTRIBUTES` and reads its handle information. A link is followed.
fn info_of_path(path: &Path) -> Result<BY_HANDLE_FILE_INFORMATION, NtfsError> {
    let target = path.display().to_string();
    let w = to_wide_nul(path.as_os_str());
    let raw = open_read_attributes(&w).map_err(|e| NtfsError::win32("CreateFileW", &target, &e))?;
    let handle = OwnedHandle::new(raw)
        .ok_or_else(|| NtfsError::Unsupported { target: target.clone(), reason: "invalid file handle" })?;
    read_info(handle.raw()).map_err(|e| NtfsError::win32("GetFileInformationByHandle", &target, &e))
}

/// Returns the 64-bit file reference number (with sequence number) of `path`.
pub fn file_id_of_path(path: &Path) -> Result<u64, NtfsError> {
    let info = info_of_path(path)?;
    Ok((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
}

/// Returns the serial number of the volume that holds `path`. A local path and a network share
/// of the same disk give the same number.
pub fn volume_serial_of_path(path: &Path) -> Result<u32, NtfsError> {
    Ok(info_of_path(path)?.dwVolumeSerialNumber)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_volume_serial_is_the_same_for_two_folders_of_one_volume() {
        let dir = std::env::temp_dir().join(format!("lsplus-meta-serial-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("f.txt"), "x").unwrap();
        let serial = volume_serial_of_path(&dir).unwrap();
        assert_eq!(volume_serial_of_path(&dir.join("a")).unwrap(), serial);
        assert_eq!(volume_serial_of_path(&dir.join("f.txt")).unwrap(), serial, "a file has the serial of its volume");
        assert!(volume_serial_of_path(&dir.join("missing")).is_err(), "a missing path is an error, not a serial");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
