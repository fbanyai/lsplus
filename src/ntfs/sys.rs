//! Process, console and time helpers.

use std::mem::size_of;

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Console::{
    GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    STD_OUTPUT_HANDLE,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
};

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

#[cfg(test)]
mod tests {
    use super::*;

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
