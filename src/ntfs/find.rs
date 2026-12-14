use std::ffi::c_void;
use std::ptr;

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, FIND_FIRST_EX_LARGE_FETCH,
    WIN32_FIND_DATAW,
};

use super::error::{win32_code, NtfsError, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES};
use super::handle::FindHandle;
use super::meta::filetime_to_i64;

/// One directory entry from `FindFirstFileExW` / `FindNextFileW`.
#[derive(Debug, Clone, Copy)]
pub struct FindData<'a> {
    /// The raw UTF-16 name, without NUL. It can contain lone surrogates.
    pub name: &'a [u16],
    pub attributes: u32,
    pub size: u64,
    /// FILETIME of the last write (100 ns ticks since 1601, UTC).
    pub mtime: i64,
}

fn name_of(data: &WIN32_FIND_DATAW) -> &[u16] {
    let end = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
    &data.cFileName[..end]
}

fn is_dot_entry(name: &[u16]) -> bool {
    name == [u16::from(b'.')] || name == [u16::from(b'.'), u16::from(b'.')]
}

/// Lists the entries of directory `dir` (UTF-16, no NUL; use a `\\?\` path for long paths).
/// Skips `.` and `..`. Calls `on_entry` for each entry.
pub fn read_dir<F>(dir: &[u16], mut on_entry: F) -> Result<(), NtfsError>
where
    F: FnMut(&FindData<'_>),
{
    let mut pattern = Vec::with_capacity(dir.len() + 3);
    pattern.extend_from_slice(dir);
    if pattern.last() != Some(&u16::from(b'\\')) {
        pattern.push(u16::from(b'\\'));
    }
    pattern.push(u16::from(b'*'));
    pattern.push(0);

    let target = || String::from_utf16_lossy(dir);
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: `pattern` is NUL-terminated and `data` is a live, writable WIN32_FIND_DATAW,
    // which is the struct that FindExInfoBasic fills. No search filter.
    let raw = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            ptr::from_mut(&mut data).cast::<c_void>(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    let handle = match raw {
        Ok(h) => FindHandle::new(h)
            .ok_or_else(|| NtfsError::Unsupported { target: target(), reason: "invalid search handle" })?,
        Err(e) if win32_code(&e) == ERROR_FILE_NOT_FOUND => return Ok(()),
        Err(e) => return Err(NtfsError::win32("FindFirstFileExW", target(), &e)),
    };
    loop {
        let name = name_of(&data);
        if !is_dot_entry(name) {
            on_entry(&FindData {
                name,
                attributes: data.dwFileAttributes,
                size: (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow),
                mtime: filetime_to_i64(data.ftLastWriteTime),
            });
        }
        // SAFETY: `handle` is an open search handle and `data` is a live, writable WIN32_FIND_DATAW.
        match unsafe { FindNextFileW(handle.raw(), &mut data) } {
            Ok(()) => {}
            Err(e) if win32_code(&e) == ERROR_NO_MORE_FILES => return Ok(()),
            Err(e) => return Err(NtfsError::win32("FindNextFileW", target(), &e)),
        }
    }
}
