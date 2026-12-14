use thiserror::Error;

pub const ERROR_FILE_NOT_FOUND: u32 = 2;
pub const ERROR_ACCESS_DENIED: u32 = 5;
pub const ERROR_NO_MORE_FILES: u32 = 18;
pub const ERROR_HANDLE_EOF: u32 = 38;
pub const ERROR_JOURNAL_DELETE_IN_PROGRESS: u32 = 1178;
pub const ERROR_JOURNAL_NOT_ACTIVE: u32 = 1179;
pub const ERROR_JOURNAL_ENTRY_DELETED: u32 = 1181;

/// Errors of the Win32 layer. Each Win32 failure keeps the error code and the volume or path.
#[derive(Debug, Error)]
pub enum NtfsError {
    #[error("{op} failed for {target}: {message} (Win32 error {code})")]
    Win32 {
        op: &'static str,
        target: String,
        code: u32,
        message: String,
    },
    #[error("{target} uses the {fs} file system, not NTFS")]
    NotNtfs { target: String, fs: String },
    #[error("{target}: {reason}")]
    Unsupported { target: String, reason: &'static str },
    #[error("malformed USN record at byte {offset}: {reason}")]
    BadRecord { offset: usize, reason: &'static str },
}

impl NtfsError {
    pub(crate) fn win32(op: &'static str, target: impl Into<String>, err: &windows::core::Error) -> Self {
        Self::Win32 {
            op,
            target: target.into(),
            code: win32_code(err),
            message: err.message().to_string().trim_end().to_string(),
        }
    }

    /// The Win32 error code, when this is a Win32 failure.
    pub fn win32_code(&self) -> Option<u32> {
        match self {
            Self::Win32 { code, .. } => Some(*code),
            _ => None,
        }
    }
}

/// Extracts the Win32 error code from an `HRESULT_FROM_WIN32` value.
pub(crate) fn win32_code(err: &windows::core::Error) -> u32 {
    let hr = err.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        hr & 0xFFFF
    } else {
        hr
    }
}
