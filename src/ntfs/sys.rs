//! Process, console and time helpers.

use std::ffi::{c_void, OsStr, OsString};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HWND, FILETIME, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC,
};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Console::{
    GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    STD_OUTPUT_HANDLE,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
};
use windows::Win32::UI::Shell::{
    SHFileOperationW, SHGetFileInfoW, ShellExecuteW, SHFILEINFOW, SHFILEOPSTRUCTW, SHGFI_ICON, SHGFI_LARGEICON,
    SHGFI_LINKOVERLAY, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO, SW_SHOWNORMAL};

use super::error::NtfsError;
use super::handle::OwnedHandle;
use super::volume::strip_verbatim;

/// `GetDriveTypeW` result for a fixed local disk.
const DRIVE_FIXED: u32 = 3;
/// Longest path that the shell accepts without the `\\?\` prefix.
const SHELL_PATH_LIMIT: usize = 260;
/// `SHFileOperationW` functions.
const FO_MOVE: u32 = 1;
const FO_DELETE: u32 = 3;
/// `SHFileOperationW` flags.
const FOF_NOCONFIRMATION: u16 = 0x0010;
const FOF_ALLOWUNDO: u16 = 0x0040;
const FOF_NOERRORUI: u16 = 0x0400;
const FOF_WANTNUKEWARNING: u16 = 0x4000;
/// `SHFileOperationW` results that mean "the user cancelled": `DE_OPCANCELLED` and `ERROR_CANCELLED`.
const FILE_OP_CANCELLED: [i32; 2] = [0x75, 1223];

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
    let params = params_line(std::env::args_os().skip(1));
    shell_execute("runas", &shell_path(&exe), Some(&params), Some(&shell_path(&dir)), &exe)
}

/// Starts a program with `args` in the current directory and does not wait for it.
/// The shell starts it, so it gets no handle of this process: a reader of a pipe from this
/// process does not wait for the program.
pub fn start_program(exe: &Path, args: &[OsString]) -> Result<(), NtfsError> {
    let dir = std::env::current_dir().map_err(|e| io_error("current_dir", "this program", &e))?;
    let params = params_line(args.iter().cloned());
    shell_execute("open", &shell_path(exe), Some(&params), Some(&shell_path(&dir)), exe)
}

/// The arguments as one NUL-terminated command line.
fn params_line(args: impl Iterator<Item = OsString>) -> Vec<u16> {
    let mut params: Vec<u16> = Vec::new();
    for arg in args {
        if !params.is_empty() {
            params.push(u16::from(b' '));
        }
        params.extend(quote_arg(&arg));
    }
    params.push(0);
    params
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

/// Sends files and directories to the Recycle Bin in one call. `Ok(false)` means that the user
/// cancelled. The caller asks for the confirmation. The shell still warns when an entry cannot go
/// to the Recycle Bin and would be deleted permanently. One bad path refuses the whole call.
pub fn shell_recycle(paths: &[PathBuf]) -> Result<bool, NtfsError> {
    file_operation(FO_DELETE, paths, None, FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING)
}

/// Moves files and directories into the directory `dest_dir` in one call. `Ok(false)` means that
/// the user cancelled. The shell asks before it replaces an entry with the same name. One bad
/// path refuses the whole call.
pub fn shell_move(paths: &[PathBuf], dest_dir: &Path) -> Result<bool, NtfsError> {
    file_operation(FO_MOVE, paths, Some(dest_dir), FOF_ALLOWUNDO)
}

/// Checks that the Windows shell can act on `path` as it is written. The shell reads a relative
/// path against its own directory and does not read the `\\?\` prefix, so both are errors.
pub fn file_op_supported(path: &Path) -> Result<(), NtfsError> {
    file_op_list("SHFileOperationW", path).map(drop)
}

/// One absolute path as an entry of a `SHFileOperationW` list: the path and one NUL.
fn file_op_list(op: &'static str, path: &Path) -> Result<Vec<u16>, NtfsError> {
    let shown = shell_path(path);
    let refuse =
        |message: &str| NtfsError::Win32 { op, target: path.to_string_lossy().into_owned(), code: 0, message: message.to_string() };
    if !shown.is_absolute() {
        return Err(refuse("the path is not absolute"));
    }
    if shown.as_os_str().encode_wide().take(4).eq(r"\\?\".encode_utf16()) {
        return Err(refuse("the path is too long for the Windows shell"));
    }
    // The shell drops a dot or a space at the end of a name, and then acts on a different entry.
    if shown.iter().any(|part| part.to_string_lossy().ends_with(['.', ' '])) {
        return Err(refuse("the Windows shell cannot handle a name that ends with a dot or a space"));
    }
    Ok(wide(shown.as_os_str()))
}

/// Calls `SHFileOperationW` once for all entries. Errors come back as a result, not as a shell
/// dialog. Every path is checked before the call, so one bad path changes nothing.
fn file_operation(func: u32, paths: &[PathBuf], dest: Option<&Path>, flags: u16) -> Result<bool, NtfsError> {
    let op_name = "SHFileOperationW";
    let Some(first) = paths.first() else {
        return Err(NtfsError::Win32 { op: op_name, target: String::new(), code: 0, message: "no path was given".to_string() });
    };
    let mut from = Vec::new();
    for path in paths {
        from.extend(file_op_list(op_name, path)?);
    }
    from.push(0);
    let to = dest
        .map(|d| {
            let mut list = file_op_list(op_name, d)?;
            list.push(0);
            Ok::<_, NtfsError>(list)
        })
        .transpose()?;
    let mut op = SHFILEOPSTRUCTW {
        wFunc: func,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: to.as_ref().map_or(PCWSTR::null(), |t| PCWSTR(t.as_ptr())),
        fFlags: flags | FOF_NOERRORUI,
        ..Default::default()
    };
    // SAFETY: `op` is a live structure. `from` and `to` are live lists that end with two NULs
    // for the whole call. A null window handle is allowed.
    let code = unsafe { SHFileOperationW(&mut op) };
    if FILE_OP_CANCELLED.contains(&code) || (code == 0 && op.fAnyOperationsAborted.as_bool()) {
        return Ok(false);
    }
    if code == 0 {
        return Ok(true);
    }
    // The shell does not say which entry failed: the error names the first path.
    Err(NtfsError::Win32 { op: op_name, target: first.to_string_lossy().into_owned(), code: code as u32, message: file_op_message(code) })
}

/// The text for a `SHFileOperationW` error. Codes 0x71 to 0x88 are `DE_*` values of the shell,
/// not Win32 codes.
fn file_op_message(code: i32) -> String {
    match code {
        0x71 => "the source and the destination are the same file".to_string(),
        0x74 => "a drive root cannot be moved or deleted".to_string(),
        0x76 => "the destination is inside the source".to_string(),
        0x78 => "access is denied".to_string(),
        0x79 | 0x7E | 0x81 | 0x82 => "the path is too long".to_string(),
        0x7B => "the path is not valid".to_string(),
        0x7C => "the path does not exist or is not valid".to_string(),
        0x7D | 0x80 => "the destination has an entry with the same name".to_string(),
        0x86 => "the destination is read-only".to_string(),
        _ if (0x71..=0x88).contains(&code) => format!("the Windows shell refused the operation (code {code:#x})"),
        0x402 => "the path does not exist".to_string(),
        _ => std::io::Error::from_raw_os_error(code).to_string(),
    }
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

/// The pixels of an icon: rows from the top, four bytes per pixel, straight (not premultiplied) alpha.
pub struct IconImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The shell icon for the type of an entry. `attrs` are the file attributes; a link gets the
/// shortcut arrow. `size` is the wanted width in pixels: up to 16 gives the small system icon,
/// more gives the large one. `name` is a bare name such as `file.pdf`. A name with a path gives
/// `None`: for a full path the shell can read the entry (an `.ico` file gave its own picture).
pub fn type_icon(name: &str, attrs: u32, size: u32) -> Option<IconImage> {
    if name.contains(['\\', '/', ':']) {
        return None;
    }
    let name = wide(OsStr::new(name));
    let kind = if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    let mut flags = SHGFI_ICON | SHGFI_USEFILEATTRIBUTES;
    flags |= if size <= 16 { SHGFI_SMALLICON } else { SHGFI_LARGEICON };
    if attrs & crate::index::attr::REPARSE_POINT != 0 {
        flags |= SHGFI_LINKOVERLAY;
    }
    let mut info = SHFILEINFOW::default();
    // SAFETY: `name` is a live, NUL-terminated wide string. `info` is a live, writable structure
    // and its size is passed. The name has no path, and `SHGFI_USEFILEATTRIBUTES` makes the shell
    // use the name and `kind` in place of an entry on the disk.
    let done = unsafe { SHGetFileInfoW(PCWSTR(name.as_ptr()), kind, Some(&mut info), size_of::<SHFILEINFOW>() as u32, flags) };
    if done == 0 || info.hIcon.is_invalid() {
        return None;
    }
    let image = icon_pixels(info.hIcon);
    // SAFETY: the shell gave this icon to the caller, and it is destroyed only here. A failure
    // leaves nothing to do.
    let _ = unsafe { DestroyIcon(info.hIcon) };
    image
}

/// Reads the pixels of a live icon. A monochrome icon has no color bitmap and gives `None`.
fn icon_pixels(icon: HICON) -> Option<IconImage> {
    let mut info = ICONINFO::default();
    // SAFETY: `icon` is a live icon and `info` is a live, writable structure.
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let image = bitmap_pixels(info.hbmColor, info.hbmMask);
    for bitmap in [info.hbmColor, info.hbmMask] {
        if !bitmap.is_invalid() {
            // SAFETY: `GetIconInfo` made this bitmap for the caller, and no device context holds it.
            let _ = unsafe { DeleteObject(bitmap) };
        }
    }
    image
}

fn bitmap_pixels(color: HBITMAP, mask: HBITMAP) -> Option<IconImage> {
    if color.is_invalid() {
        return None;
    }
    let mut size = BITMAP::default();
    // SAFETY: `color` is a live bitmap. `size` is a live, writable BITMAP and its size is passed.
    let read = unsafe { GetObjectW(color, size_of::<BITMAP>() as i32, Some(std::ptr::from_mut(&mut size).cast::<c_void>())) };
    if read == 0 || size.bmWidth <= 0 || size.bmHeight <= 0 {
        return None;
    }
    let (width, height) = (size.bmWidth, size.bmHeight);
    // SAFETY: a memory device context has no preconditions. It is deleted below.
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }
    let pixels = dib_bits(dc, color, width, height).zip(dib_bits(dc, mask, width, height));
    // SAFETY: `dc` was created above and is not used after this call.
    let _ = unsafe { DeleteDC(dc) };
    let (mut rgba, mask) = pixels?;
    // An icon with no alpha channel reads as fully transparent. Its mask says what to show:
    // a white mask pixel is transparent.
    let has_alpha = rgba.chunks_exact(4).any(|p| p[3] != 0);
    for (pixel, mask) in rgba.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
        pixel.swap(0, 2);
        if !has_alpha {
            pixel[3] = if mask[0] == 0 { u8::MAX } else { 0 };
        }
    }
    Some(IconImage { width: width as u32, height: height as u32, rgba })
}

/// The bitmap as 32-bit BGRA rows from the top.
fn dib_bits(dc: HDC, bitmap: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // A negative height asks for the top row first.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bytes = vec![0u8; width as usize * height as usize * 4];
    // SAFETY: `dc` and `bitmap` are live. `bytes` holds `height` rows of `width` 32-bit pixels,
    // which is what `info` asks for. A 32-bit `BI_RGB` read writes no color table.
    let lines = unsafe {
        GetDIBits(dc, bitmap, 0, height as u32, Some(bytes.as_mut_ptr().cast::<c_void>()), &mut info, DIB_RGB_COLORS)
    };
    (lines == height).then_some(bytes)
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

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsplus-sys-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        dir
    }

    #[test]
    fn move_puts_the_entry_in_the_destination_and_keeps_its_content() {
        let dir = scratch("move");
        let source = dir.join("a b, c.txt");
        std::fs::write(&source, "content").unwrap();
        std::fs::write(dir.join("other.txt"), "x").unwrap();
        assert!(shell_move(std::slice::from_ref(&source), &dir.join("dest")).unwrap());
        assert!(!source.exists(), "the source is gone");
        assert_eq!(std::fs::read_to_string(dir.join(r"dest\a b, c.txt")).unwrap(), "content");
        assert!(dir.join("other.txt").exists(), "only the named entry moves");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_operations_refuse_bad_paths_and_change_nothing() {
        let dir = scratch("refuse");
        let file = dir.join("keep.txt");
        std::fs::write(&file, "x").unwrap();
        let err = shell_move(&[PathBuf::from("keep.txt")], &dir.join("dest")).unwrap_err();
        assert!(err.to_string().contains("not absolute"), "{err}");
        let err = shell_recycle(&[PathBuf::from(r"..\keep.txt")]).unwrap_err();
        assert!(err.to_string().contains("not absolute"), "{err}");
        let long = dir.join("d".repeat(200)).join("e".repeat(200));
        let err = shell_recycle(&[PathBuf::from(format!(r"\\?\{}", long.display()))]).unwrap_err();
        assert!(err.to_string().contains("too long"), "{err}");
        // `report.` and `report` both exist. The shell would act on `report` for the name `report.`.
        let plain = dir.join("report");
        std::fs::write(&plain, "plain").unwrap();
        std::fs::write(format!(r"\\?\{}\report.", dir.display()), "dot").unwrap();
        for bad in ["report.", "report ", r"sub.\file.txt", r"sub \file.txt"] {
            let err = shell_recycle(&[dir.join(bad)]).unwrap_err();
            assert!(err.to_string().contains("dot or a space"), "{bad}: {err}");
            let err = shell_move(&[dir.join(bad)], &dir.join("dest")).unwrap_err();
            assert!(err.to_string().contains("dot or a space"), "{bad}: {err}");
        }
        assert_eq!(std::fs::read_to_string(&plain).unwrap(), "plain", "the entry without the dot stays");
        assert!(!dir.join(r"dest\report").exists());
        assert!(shell_move(&[dir.join("missing.txt")], &dir.join("dest")).is_err(), "a missing source is an error");
        assert!(shell_recycle(&[dir.join("missing.txt")]).is_err(), "a missing entry is an error");
        assert!(file.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn move_takes_many_entries_in_one_call_and_leaves_the_others() {
        let dir = scratch("move-many");
        let folder = dir.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("inner.txt"), "inner").unwrap();
        std::fs::write(dir.join("one.txt"), "1").unwrap();
        std::fs::write(dir.join("three.txt"), "3").unwrap();
        assert!(shell_move(&[dir.join("one.txt"), folder.clone()], &dir.join("dest")).unwrap());
        assert!(!dir.join("one.txt").exists() && !folder.exists());
        assert_eq!(std::fs::read_to_string(dir.join(r"dest\one.txt")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(dir.join(r"dest\folder\inner.txt")).unwrap(), "inner");
        assert!(dir.join("three.txt").exists(), "the entry that was not named stays");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_batch_with_one_bad_path_changes_nothing_and_names_that_path() {
        let dir = scratch("batch-bad");
        std::fs::write(dir.join("good.txt"), "x").unwrap();
        let bad = dir.join("bad.");
        let err = shell_move(&[dir.join("good.txt"), bad.clone()], &dir.join("dest")).unwrap_err();
        assert!(err.to_string().contains("dot or a space") && err.to_string().contains("bad."), "{err}");
        let err = shell_recycle(&[dir.join("good.txt"), bad.clone()]).unwrap_err();
        assert!(err.to_string().contains("bad."), "{err}");
        assert!(dir.join("good.txt").exists() && !dir.join(r"dest\good.txt").exists());
        assert!(file_op_supported(&dir.join("good.txt")).is_ok());
        assert!(file_op_supported(&bad).is_err());
        assert!(file_op_supported(Path::new("relative.txt")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_empty_batch_is_an_error() {
        assert!(shell_move(&[], Path::new(r"C:\")).is_err());
        assert!(shell_recycle(&[]).is_err());
    }

    /// Run by hand: it leaves two small files in the Recycle Bin of the user.
    #[test]
    #[ignore = "puts files in the Recycle Bin"]
    fn recycle_removes_only_the_named_entries() {
        let dir = scratch("recycle");
        let (a, b) = (dir.join("gone-a.txt"), dir.join("gone-b.txt"));
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&b, "x").unwrap();
        std::fs::write(dir.join("stay.txt"), "x").unwrap();
        assert!(shell_recycle(&[a.clone(), b.clone()]).unwrap());
        assert!(!a.exists() && !b.exists());
        assert!(dir.join("stay.txt").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_op_codes_have_clear_messages() {
        assert_eq!(file_op_message(0x78), "access is denied");
        assert!(file_op_message(0x7C).contains("does not exist"));
        assert!(file_op_message(0x88).contains("0x88"));
    }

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
    fn type_icons_need_no_file_on_disk_and_have_visible_pixels() {
        use crate::index::attr;

        let missing = "lsplus-no-such-file.txt";
        assert!(!Path::new(missing).exists());
        for path in [r"Z:\no\such\missing.txt", "dir/file.txt", "C:file.txt"] {
            assert!(type_icon(path, attr::ARCHIVE, 16).is_none(), "{path}: a name with a path is refused");
        }
        let cases = [
            ("file.txt", attr::ARCHIVE, 16),
            (missing, attr::ARCHIVE, 16),
            ("folder", attr::DIRECTORY, 16),
            ("folder", attr::DIRECTORY, 32),
            ("link", attr::DIRECTORY | attr::REPARSE_POINT, 16),
        ];
        for (name, attrs, size) in cases {
            let icon = type_icon(name, attrs, size).unwrap_or_else(|| panic!("no icon for {name} at {size}"));
            assert!(icon.width > 0 && icon.height == icon.width, "{name}: {}x{}", icon.width, icon.height);
            assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize, "{name}");
            assert!(icon.rgba.chunks_exact(4).any(|p| p[3] != 0), "{name}: fully transparent");
        }
    }

    #[test]
    fn peak_memory_is_reported() {
        assert!(peak_memory().unwrap() > 0);
    }
}
