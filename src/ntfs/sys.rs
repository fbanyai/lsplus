//! Process, console and time helpers.

use std::ffi::{c_void, OsStr};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HWND, FILETIME, SYSTEMTIME};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::Console::{
    GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    STD_OUTPUT_HANDLE,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::error::NtfsError;
use super::handle::OwnedHandle;
use super::volume::strip_verbatim;

/// `GetDriveTypeW` result for a fixed local disk.
const DRIVE_FIXED: u32 = 3;
/// Longest path that the shell accepts without the `\\?\` prefix.
const SHELL_PATH_LIMIT: usize = 260;

/// A calendar date and time without a time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CivilTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

impl From<SYSTEMTIME> for CivilTime {
    fn from(st: SYSTEMTIME) -> Self {
        Self { year: st.wYear, month: st.wMonth, day: st.wDay, hour: st.wHour, minute: st.wMinute, second: st.wSecond }
    }
}

/// Peak working set of this process, in bytes.
pub fn peak_memory() -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no close; `counters` is a live,
    // writable struct and its size is passed.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) }.ok()?;
    Some(counters.PeakWorkingSetSize as u64)
}

/// Turns on ANSI escape processing for the console on stdout. Returns `false` when this fails.
pub fn enable_vt_mode() -> bool {
    // SAFETY: GetStdHandle has no preconditions; the handle belongs to the process and is not closed here.
    let Ok(handle) = (unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }) else {
        return false;
    };
    let mut mode = CONSOLE_MODE::default();
    // SAFETY: `handle` is the stdout handle and `mode` is a live, writable value.
    if unsafe { GetConsoleMode(handle, &mut mode) }.is_err() {
        return false;
    }
    if mode.contains(ENABLE_VIRTUAL_TERMINAL_PROCESSING) {
        return true;
    }
    // SAFETY: `handle` is a console handle (GetConsoleMode succeeded); this sets only an output mode flag.
    unsafe { SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) }.is_ok()
}

/// Converts a FILETIME (UTC) to local calendar time.
pub fn filetime_to_local(ft: i64) -> Option<CivilTime> {
    if ft < 0 {
        return None;
    }
    let f = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: all pointers refer to live stack values of the correct types.
    unsafe { FileTimeToSystemTime(&f, &mut utc) }.ok()?;
    // SAFETY: as above; `None` selects the current time zone.
    unsafe { SystemTimeToTzSpecificLocalTime(None, &utc, &mut local) }.ok()?;
    Some(local.into())
}

/// Converts a local calendar time to a FILETIME (UTC). Returns `None` for an invalid date.
pub fn local_to_filetime(t: CivilTime) -> Option<i64> {
    let local = SYSTEMTIME {
        wYear: t.year,
        wMonth: t.month,
        wDayOfWeek: 0,
        wDay: t.day,
        wHour: t.hour,
        wMinute: t.minute,
        wSecond: t.second,
        wMilliseconds: 0,
    };
    let mut utc = SYSTEMTIME::default();
    let mut f = FILETIME::default();
    // SAFETY: all pointers refer to live stack values of the correct types; `None` selects the current time zone.
    unsafe { TzSpecificLocalTimeToSystemTime(None, &local, &mut utc) }.ok()?;
    // SAFETY: as above.
    unsafe { SystemTimeToFileTime(&utc, &mut f) }.ok()?;
    Some((i64::from(f.dwHighDateTime) << 32) | i64::from(f.dwLowDateTime))
}

/// `true` when this process runs with an elevated token (administrator).
pub fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: GetCurrentProcess returns a pseudo handle; `token` is a live, writable handle slot.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let Some(token) = OwnedHandle::new(token) else {
        return false;
    };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    // SAFETY: `token` is a live token handle with TOKEN_QUERY; the buffer is a live TOKEN_ELEVATION
    // and its size is passed; `returned` is a live u32.
    let ok = unsafe {
        GetTokenInformation(
            token.raw(),
            TokenElevation,
            Some(std::ptr::from_mut(&mut elevation).cast::<c_void>()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    }
    .is_ok();
    ok && elevation.TokenIsElevated != 0
}

/// Starts this executable again with the same arguments and the `runas` verb (a UAC prompt).
/// The copy starts in the current directory, so relative arguments mean the same.
/// It does not end this process. A refused prompt is an error.
pub fn restart_elevated() -> Result<(), NtfsError> {
    let exe = std::env::current_exe().map_err(|e| io_error("current_exe", "this program", &e))?;
    let dir = std::env::current_dir().map_err(|e| io_error("current_dir", "this program", &e))?;
    let mut params: Vec<u16> = Vec::new();
    for arg in std::env::args_os().skip(1) {
        if !params.is_empty() {
            params.push(u16::from(b' '));
        }
        params.extend(quote_arg(&arg));
    }
    params.push(0);
    shell_execute("runas", &shell_path(&exe), Some(&params), Some(&shell_path(&dir)), &exe)
}

/// Opens a file or a directory with its default program.
pub fn shell_open(path: &Path) -> Result<(), NtfsError> {
    shell_execute("open", &shell_path(path), None, None, path)
}

/// Opens Explorer with the entry selected. A drive root has no entry to select, so it opens.
pub fn shell_reveal(path: &Path) -> Result<(), NtfsError> {
    let shown = shell_path(path);
    if is_drive_root(&shown) {
        return shell_open(path);
    }
    let mut cmd = Command::new("explorer.exe");
    cmd.raw_arg(reveal_arg(&shown));
    // Explorer exits with 1 also on success, so only the start is checked.
    cmd.spawn().map(drop).map_err(|e| io_error("explorer.exe", &path.to_string_lossy(), &e))
}

/// Explorer needs the whole `/select,"<path>"` as one argument. `raw_arg` keeps the quotes as
/// written, so spaces and commas in the path work. A path cannot contain a `"` on Windows.
fn reveal_arg(path: &Path) -> String {
    format!("/select,\"{}\"", path.to_string_lossy())
}

/// `true` for `C:` and `C:\`.
fn is_drive_root(path: &Path) -> bool {
    matches!(path.to_string_lossy().as_bytes(), [d, b':'] | [d, b':', b'\\'] if d.is_ascii_alphabetic())
}

/// The roots of the fixed local drives, such as `C:\`.
pub fn fixed_drives() -> Vec<String> {
    // SAFETY: GetLogicalDrives has no preconditions.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| format!("{}:\\", char::from(b'A' + bit)))
        .filter(|root| {
            let w = wide(OsStr::new(root));
            // SAFETY: `w` is a live, NUL-terminated wide string.
            unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) == DRIVE_FIXED }
        })
        .collect()
}

/// The path in the form that the shell reads. `ShellExecuteW` and Explorer do not read the
/// `\\?\` prefix reliably, so a drive path loses it when it fits in `MAX_PATH` (counted in UTF-16 units). A longer path
/// keeps the prefix, because the plain form would fail.
fn shell_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let plain = strip_verbatim(&text);
    if plain.len() != text.len() && plain.encode_utf16().count() < SHELL_PATH_LIMIT {
        PathBuf::from(plain)
    } else {
        path.to_path_buf()
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Quotes one argument for a Windows command line (the rules of `CommandLineToArgvW`).
fn quote_arg(arg: &OsStr) -> Vec<u16> {
    let units: Vec<u16> = arg.encode_wide().collect();
    let plain = !units.is_empty() && !units.iter().any(|&c| c == u16::from(b' ') || c == u16::from(b'\t') || c == u16::from(b'"'));
    if plain {
        return units;
    }
    let mut out = vec![u16::from(b'"')];
    let mut backslashes = 0usize;
    for c in units {
        if c == u16::from(b'\\') {
            backslashes += 1;
            continue;
        }
        if c == u16::from(b'"') {
            // Backslashes before a quote are doubled, and the quote is escaped.
            out.extend(std::iter::repeat(u16::from(b'\\')).take(backslashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat(u16::from(b'\\')).take(backslashes));
        }
        backslashes = 0;
        out.push(c);
    }
    // Backslashes before the closing quote are doubled.
    out.extend(std::iter::repeat(u16::from(b'\\')).take(backslashes * 2));
    out.push(u16::from(b'"'));
    out
}

/// Calls `ShellExecuteW`. A result of 32 or less is an error code. `params` is NUL-terminated.
fn shell_execute(verb: &str, file: &Path, params: Option<&[u16]>, dir: Option<&Path>, target: &Path) -> Result<(), NtfsError> {
    let verb_w = wide(OsStr::new(verb));
    let file_w = wide(file.as_os_str());
    let dir_w = dir.map(|d| wide(d.as_os_str()));
    let params = params.map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
    let dir = dir_w.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
    // SAFETY: `verb_w`, `file_w`, `params` and `dir` are live, NUL-terminated wide strings (or
    // null) for the whole call; a null window handle is allowed.
    let result = unsafe { ShellExecuteW(HWND::default(), PCWSTR(verb_w.as_ptr()), PCWSTR(file_w.as_ptr()), params, dir, SW_SHOWNORMAL) };
    let code = result.0 as usize;
    if code > 32 {
        return Ok(());
    }
    let last_error = std::io::Error::last_os_error().raw_os_error();
    Err(NtfsError::Win32 {
        op: "ShellExecuteW",
        target: target.to_string_lossy().into_owned(),
        code: code as u32,
        message: shell_error_message(code, last_error, verb == "runas"),
    })
}

/// The text for a `ShellExecuteW` result of 32 or less. Codes 26 to 32 are `SE_ERR_*` values, not
/// Win32 codes. A refused UAC prompt gives code 5 (access denied) and last error 1223.
fn shell_error_message(code: usize, last_error: Option<i32>, elevating: bool) -> String {
    const ERROR_CANCELLED: i32 = 1223;
    if elevating && (last_error == Some(ERROR_CANCELLED) || code == 5) {
        return "the elevation request was refused or cancelled".to_string();
    }
    match code {
        26 => "a sharing violation occurred".to_string(),
        27 => "the file name association is incomplete or not valid".to_string(),
        28 => "the DDE transaction timed out".to_string(),
        29 => "the DDE transaction failed".to_string(),
        30 => "the DDE transaction is busy".to_string(),
        31 => "no program is associated with this file type".to_string(),
        32 => "a required DLL was not found".to_string(),
        _ => std::io::Error::from_raw_os_error(code as i32).to_string(),
    }
}

fn io_error(op: &'static str, target: &str, e: &std::io::Error) -> NtfsError {
    NtfsError::Win32 {
        op,
        target: target.to_string(),
        code: e.raw_os_error().map_or(0, |c| c as u32),
        message: e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quoted(s: &str) -> String {
        String::from_utf16(&quote_arg(OsStr::new(s))).unwrap()
    }

    #[test]
    fn arguments_are_quoted_for_a_command_line() {
        assert_eq!(quoted("plain"), "plain");
        assert_eq!(quoted(""), "\"\"");
        assert_eq!(quoted("a b"), "\"a b\"");
        assert_eq!(quoted(r"C:\my dir\"), r#""C:\my dir\\""#);
        assert_eq!(quoted(r"C:\no_space\file"), r"C:\no_space\file");
        assert_eq!(quoted(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quoted(r#"a\"b"#), r#""a\\\"b""#);
    }

    #[test]
    fn shell_path_drops_the_prefix_only_for_short_paths() {
        assert_eq!(shell_path(Path::new(r"\\?\C:\Users\x")), Path::new(r"C:\Users\x"));
        assert_eq!(shell_path(Path::new(r"C:\Users\x")), Path::new(r"C:\Users\x"));
        let long = format!(r"\\?\C:\{}", "d".repeat(300));
        assert_eq!(shell_path(Path::new(&long)), Path::new(&long));
        assert_eq!(shell_path(Path::new(r"\\?\UNC\srv\share")), Path::new(r"\\?\UNC\srv\share"));
    }

    #[test]
    fn fixed_drives_include_the_current_drive() {
        let drives = fixed_drives();
        assert!(!drives.is_empty());
        assert!(drives.iter().all(|d| d.len() == 3 && d.ends_with(r":\")), "{drives:?}");
        let cwd = std::env::current_dir().unwrap();
        let text = cwd.to_string_lossy();
        let drive = format!("{}\\", strip_verbatim(&text)[..2].to_ascii_uppercase());
        let temp = std::env::temp_dir();
        let temp_drive = format!("{}\\", strip_verbatim(&temp.to_string_lossy())[..2].to_ascii_uppercase());
        assert!(drives.contains(&drive) || drives.contains(&temp_drive), "{drives:?} vs {drive} / {temp_drive}");
    }

    #[test]
    fn elevation_matches_fsutil() {
        // `fsutil dirty query` succeeds only in an elevated process, and needs no service.
        let drive = std::env::var("SystemDrive").unwrap();
        let elevated = Command::new("fsutil").args(["dirty", "query", &drive]).output().unwrap().status.success();
        assert_eq!(is_elevated(), elevated);
    }

    #[test]
    fn shell_path_counts_utf16_units() {
        // 200 characters of 2 bytes each: 400 UTF-8 bytes, 200 UTF-16 units.
        let short = format!(r"\\?\C:\{}", "é".repeat(200));
        assert!(short.len() > SHELL_PATH_LIMIT);
        assert_eq!(shell_path(Path::new(&short)), Path::new(&short[4..]));
        // 300 UTF-16 units stay verbatim.
        let long = format!(r"\\?\C:\{}", "é".repeat(300));
        assert_eq!(shell_path(Path::new(&long)), Path::new(&long));
    }

    #[test]
    fn reveal_argument_quotes_the_path() {
        assert_eq!(reveal_arg(Path::new(r"C:\Users\x\file.txt")), r#"/select,"C:\Users\x\file.txt""#);
        assert_eq!(reveal_arg(Path::new(r"C:\My Dir\a, b.txt")), r#"/select,"C:\My Dir\a, b.txt""#);
    }

    #[test]
    fn drive_roots_are_detected() {
        assert!(is_drive_root(Path::new(r"C:\")));
        assert!(is_drive_root(Path::new("d:")));
        assert!(!is_drive_root(Path::new(r"C:\Users")));
        assert!(!is_drive_root(Path::new(r"\\srv\share")));
        assert!(is_drive_root(&shell_path(Path::new(r"\\?\C:\"))));
    }

    #[test]
    fn shell_errors_have_clear_messages() {
        assert!(shell_error_message(5, Some(1223), true).contains("refused"));
        assert!(shell_error_message(5, None, true).contains("refused"));
        assert!(!shell_error_message(5, None, false).contains("refused"), "access denied without runas");
        assert!(shell_error_message(31, None, false).contains("associated"));
        assert!(shell_error_message(26, None, false).contains("sharing"));
        assert!(shell_error_message(32, None, false).contains("DLL"));
        assert!(shell_error_message(2, None, false).to_lowercase().contains("cannot find the file"));
    }

    #[test]
    fn local_time_round_trip() {
        let t = CivilTime { year: 2026, month: 3, day: 14, hour: 15, minute: 9, second: 26 };
        let ft = local_to_filetime(t).unwrap();
        assert_eq!(filetime_to_local(ft), Some(t));
    }

    #[test]
    fn invalid_date_is_rejected() {
        let t = CivilTime { year: 2026, month: 13, day: 1, hour: 0, minute: 0, second: 0 };
        assert_eq!(local_to_filetime(t), None);
        assert_eq!(filetime_to_local(-1), None);
    }

    #[test]
    fn peak_memory_is_reported() {
        assert!(peak_memory().unwrap() > 0);
    }
}
