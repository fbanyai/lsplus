//! All Win32 access of the crate. This is the only module that contains `unsafe` code.
//!
//! - `volume`: find and open the volume of a path.
//! - `usn`: enumerate the MFT and read the USN journal (`FSCTL_*` calls).
//! - `records`: parse `USN_RECORD_V2` / `USN_RECORD_V3` buffers (safe code).
//! - `meta`: size, timestamps and folder records by file ID (`OpenFileById`).
//! - `find`: directory listing for the fallback walker (`FindFirstFileExW`).
//! - `sys`: console, memory and time helpers.
#![warn(clippy::undocumented_unsafe_blocks)]

pub mod error;
pub mod find;
mod handle;
pub mod meta;
pub mod records;
pub mod sys;
pub mod usn;
pub mod volume;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

pub use error::NtfsError;

/// Converts `s` to a NUL-terminated UTF-16 string for Win32 calls.
pub(crate) fn to_wide_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// Converts a NUL-terminated (or full) UTF-16 buffer to a `String`. Invalid units become U+FFFD.
pub(crate) fn from_wide_buf(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
