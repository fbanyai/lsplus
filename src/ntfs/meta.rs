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
use windows::Win32::System::Ioctl::FSCTL_READ_FILE_USN_DATA;
use windows::Win32::System::IO::DeviceIoControl;

use super::error::NtfsError;
use super::handle::OwnedHandle;
use super::records::parse_record;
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

/// The MFT record of one folder, as the volume scan gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    /// File reference number, with the sequence number.
    pub frn: u64,
    pub parent: u64,
    pub attrs: u32,
    pub name: String,
}

/// A source of single folder records by file reference number.
pub trait FolderSource {
    /// Returns `None` when the record cannot be read (deleted, access denied). The caller checks
    /// the sequence number and the directory attribute.
    fn folder(&self, frn: u64) -> Option<Folder>;
}

/// Output of `FSCTL_READ_FILE_USN_DATA`: one record header and a name of at most 255 units.
#[repr(C, align(8))]
struct RecordBuffer([u8; 1024]);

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

impl FolderSource for OpenByIdSource {
    /// `FSCTL_READ_FILE_USN_DATA` gives the same record as the volume scan. So the attributes
    /// follow the same rules, and parent, name and attributes come from one point in time.
    fn folder(&self, frn: u64) -> Option<Folder> {
        let handle = self.open(frn)?;
        let mut buf = RecordBuffer([0; 1024]);
        let mut returned = 0u32;
        // SAFETY: `handle` is open; the output pointer refers to a live, writable, 8-byte aligned
        // buffer of the size passed. The call is synchronous (no OVERLAPPED) and only reads.
        unsafe {
            DeviceIoControl(
                handle.raw(),
                FSCTL_READ_FILE_USN_DATA,
                None,
                0,
                Some(buf.0.as_mut_ptr().cast::<c_void>()),
                buf.0.len() as u32,
                Some(&mut returned),
                None,
            )
        }
        .ok()?;
        let rec = parse_record(buf.0.get(..returned as usize)?, 0).ok()?.0?;
        Some(Folder {
            frn: u64::try_from(rec.file_id).ok()?,
            parent: u64::try_from(rec.parent_id).ok()?,
            attrs: rec.attributes,
            name: rec.name_lossy(),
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
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    use super::*;
    use crate::filter::is_hidden;
    use crate::index::attr;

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

    /// This needs no elevation: it opens only folders that the test made.
    #[test]
    fn a_folder_record_has_the_parent_the_name_and_the_attributes() {
        let dir = std::env::temp_dir().join(format!("lsplus-meta-folder-{}", std::process::id()));
        let sub = dir.join("Sub folder");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("f.txt"), "x").unwrap();
        let root = super::super::volume::locate(&dir).unwrap().root;
        let src = OpenByIdSource::new(&root).unwrap();
        let (dir_id, sub_id) = (file_id_of_path(&dir).unwrap(), file_id_of_path(&sub).unwrap());

        let got = src.folder(sub_id).unwrap();
        assert_eq!((got.frn, got.parent, got.name.as_str()), (sub_id, dir_id, "Sub folder"));
        assert!(got.attrs & attr::DIRECTORY != 0 && !is_hidden(got.attrs));
        let file = src.folder(file_id_of_path(&dir.join("f.txt")).unwrap()).unwrap();
        assert_eq!(file.attrs & attr::DIRECTORY, 0, "the attributes tell a file from a folder");

        assert!(std::process::Command::new("attrib").arg("+h").arg(&sub).status().unwrap().success());
        assert!(is_hidden(src.folder(sub_id).unwrap().attrs));

        // A junction gives its own record, not the record of its target.
        let link = dir.join("link");
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&sub).output().unwrap();
        assert!(made.status.success(), "{made:?}");
        let opened = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(&link)
            .unwrap();
        let info = read_info(HANDLE(opened.as_raw_handle())).unwrap();
        drop(opened);
        let got = src.folder((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)).unwrap();
        assert_eq!((got.parent, got.name.as_str(), got.attrs), (dir_id, "link", info.dwFileAttributes));
        assert!(got.attrs & attr::DIRECTORY != 0 && got.attrs & attr::REPARSE_POINT != 0);

        let next = sub_id.wrapping_add(1 << 48);
        assert_eq!(src.folder(next), None, "another sequence number of the same record");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(src.folder(sub_id), None, "a deleted folder");
    }
}
