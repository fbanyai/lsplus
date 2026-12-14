use std::ffi::OsStr;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use super::error::NtfsError;
use super::handle::OwnedHandle;
use super::{from_wide_buf, to_wide_nul};

const DRIVE_REMOTE: u32 = 4;
const PATH_BUF: usize = 32_768;

/// Identity of the volume that holds a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    /// Mount point with a trailing backslash, for example `C:\` or `D:\Mount\`.
    pub root: String,
    /// Device path to open, for example `\\.\C:` or `\\?\Volume{...}`.
    pub device: String,
    /// File system name, for example `NTFS`.
    pub fs_name: String,
    pub serial: u32,
}

/// Removes a `\\?\` prefix in front of a drive letter (`\\?\C:\x` becomes `C:\x`).
pub fn strip_verbatim(path: &str) -> &str {
    match path.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => path,
    }
}

/// Finds the volume that holds `path`. `path` must be absolute.
pub fn locate(path: &Path) -> Result<VolumeInfo, NtfsError> {
    let target = path.display().to_string();
    let wide = to_wide_nul(path.as_os_str());
    let mut buf = vec![0u16; PATH_BUF];
    // SAFETY: `wide` is NUL-terminated and lives for the call; the binding passes the length of `buf`.
    unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut buf) }
        .map_err(|e| NtfsError::win32("GetVolumePathNameW", &target, &e))?;
    let raw_root = from_wide_buf(&buf);
    let mut root = strip_verbatim(&raw_root).to_string();
    if !root.ends_with('\\') {
        root.push('\\');
    }
    if root.starts_with(r"\\") {
        return Err(NtfsError::Unsupported { target: root, reason: "network or device path, no NTFS volume handle" });
    }
    let root_w = to_wide_nul(OsStr::new(&root));
    // SAFETY: `root_w` is NUL-terminated and lives for the call.
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) };
    if drive_type == DRIVE_REMOTE {
        return Err(NtfsError::Unsupported { target: root, reason: "network drive" });
    }

    let mut fs = [0u16; 64];
    let mut serial = 0u32;
    // SAFETY: `root_w` is NUL-terminated; `serial` and `fs` are live, writable buffers for the call.
    unsafe { GetVolumeInformationW(PCWSTR(root_w.as_ptr()), None, Some(&mut serial), None, None, Some(&mut fs)) }
        .map_err(|e| NtfsError::win32("GetVolumeInformationW", &root, &e))?;

    let device = if root.len() == 3 && root.as_bytes()[1] == b':' {
        format!(r"\\.\{}", &root[..2])
    } else {
        let mut name = [0u16; 64];
        // SAFETY: `root_w` is NUL-terminated and ends with a backslash, as the API needs; `name` is writable.
        unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root_w.as_ptr()), &mut name) }
            .map_err(|e| NtfsError::win32("GetVolumeNameForVolumeMountPointW", &root, &e))?;
        from_wide_buf(&name).trim_end_matches('\\').to_string()
    };

    Ok(VolumeInfo { root, device, fs_name: from_wide_buf(&fs), serial })
}

/// An open, read-only NTFS volume handle.
#[derive(Debug)]
pub struct Volume {
    handle: OwnedHandle,
    info: VolumeInfo,
}

impl Volume {
    /// Opens the volume for reading. Fails for a file system that is not NTFS.
    /// Without elevation, this fails with Win32 error 5 (access denied).
    pub fn open(info: VolumeInfo) -> Result<Self, NtfsError> {
        if !info.fs_name.eq_ignore_ascii_case("NTFS") {
            return Err(NtfsError::NotNtfs { target: info.root.clone(), fs: info.fs_name.clone() });
        }
        let dev = to_wide_nul(OsStr::new(&info.device));
        // SAFETY: `dev` is NUL-terminated and lives for the call. The access is GENERIC_READ only,
        // no security attributes and no template handle.
        let raw = unsafe {
            CreateFileW(
                PCWSTR(dev.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                HANDLE::default(),
            )
        }
        .map_err(|e| NtfsError::win32("CreateFileW", &info.device, &e))?;
        let handle = OwnedHandle::new(raw)
            .ok_or_else(|| NtfsError::Unsupported { target: info.device.clone(), reason: "invalid volume handle" })?;
        Ok(Self { handle, info })
    }

    pub fn info(&self) -> &VolumeInfo {
        &self.info
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.handle.raw()
    }

    pub(crate) fn target(&self) -> String {
        format!("{} ({})", self.info.root, self.info.device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_verbatim_drive_prefix_only() {
        assert_eq!(strip_verbatim(r"\\?\C:\Windows"), r"C:\Windows");
        assert_eq!(strip_verbatim(r"\\?\UNC\server\share"), r"\\?\UNC\server\share");
        assert_eq!(strip_verbatim(r"C:\x"), r"C:\x");
    }

    #[test]
    fn locates_temp_volume() {
        let info = locate(&std::env::temp_dir()).unwrap();
        assert!(info.root.ends_with('\\'));
        assert!(!info.fs_name.is_empty());
    }
}
