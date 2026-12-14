use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use windows::Win32::System::Ioctl::{FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL};
use windows::Win32::System::IO::DeviceIoControl;

use super::error::{
    win32_code, NtfsError, ERROR_HANDLE_EOF, ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_NOT_ACTIVE,
};
use super::records::{RecordIter, UsnRecord};
use super::volume::Volume;

/// Output buffer size for the enumeration and journal reads.
pub const BUFFER_SIZE: usize = 1 << 20;

#[repr(C)]
struct MftEnumDataV0 {
    start_file_reference_number: u64,
    low_usn: i64,
    high_usn: i64,
}

#[repr(C)]
#[derive(Default)]
struct UsnJournalDataV0 {
    usn_journal_id: u64,
    first_usn: i64,
    next_usn: i64,
    lowest_valid_usn: i64,
    max_usn: i64,
    maximum_size: u64,
    allocation_delta: u64,
}

#[repr(C)]
struct ReadUsnJournalDataV0 {
    start_usn: i64,
    reason_mask: u32,
    return_only_on_close: u32,
    timeout: u64,
    bytes_to_wait_for: u64,
    usn_journal_id: u64,
}

/// State of the change journal at query time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalInfo {
    pub journal_id: u64,
    pub first_usn: i64,
    pub next_usn: i64,
    pub lowest_valid_usn: i64,
}

fn first_u64(buf: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&buf[..8]);
    u64::from_le_bytes(a)
}

impl Volume {
    /// Queries the USN journal. Returns `None` when the journal is not active.
    pub fn query_journal(&self) -> Result<Option<JournalInfo>, NtfsError> {
        let mut data = UsnJournalDataV0::default();
        let mut returned = 0u32;
        // SAFETY: no input buffer; the output pointer refers to a live, writable struct of the size
        // passed. The call is synchronous (no OVERLAPPED).
        let result = unsafe {
            DeviceIoControl(
                self.raw(),
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some(ptr::from_mut(&mut data).cast::<c_void>()),
                size_of::<UsnJournalDataV0>() as u32,
                Some(&mut returned),
                None,
            )
        };
        match result {
            Ok(()) => Ok(Some(JournalInfo {
                journal_id: data.usn_journal_id,
                first_usn: data.first_usn,
                next_usn: data.next_usn,
                lowest_valid_usn: data.lowest_valid_usn,
            })),
            Err(e) if matches!(win32_code(&e), ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_DELETE_IN_PROGRESS) => Ok(None),
            Err(e) => Err(NtfsError::win32("FSCTL_QUERY_USN_JOURNAL", self.target(), &e)),
        }
    }

    /// Enumerates every MFT record with `FSCTL_ENUM_USN_DATA` (`MFT_ENUM_DATA_V0`).
    ///
    /// Calls `on_record` for each record; it returns `false` to stop. Returns the number of records.
    pub fn enum_records<F>(&self, high_usn: i64, mut on_record: F) -> Result<u64, NtfsError>
    where
        F: FnMut(&UsnRecord<'_>) -> bool,
    {
        let mut buf = vec![0u8; BUFFER_SIZE];
        let mut input = MftEnumDataV0 { start_file_reference_number: 0, low_usn: 0, high_usn };
        let mut count = 0u64;
        loop {
            let mut returned = 0u32;
            // SAFETY: `input` and `buf` live for the call and the sizes passed match them.
            // The call is synchronous (no OVERLAPPED).
            let result = unsafe {
                DeviceIoControl(
                    self.raw(),
                    FSCTL_ENUM_USN_DATA,
                    Some(ptr::from_ref(&input).cast::<c_void>()),
                    size_of::<MftEnumDataV0>() as u32,
                    Some(buf.as_mut_ptr().cast::<c_void>()),
                    buf.len() as u32,
                    Some(&mut returned),
                    None,
                )
            };
            if let Err(e) = result {
                if win32_code(&e) == ERROR_HANDLE_EOF {
                    break;
                }
                return Err(NtfsError::win32("FSCTL_ENUM_USN_DATA", self.target(), &e));
            }
            let returned = (returned as usize).min(buf.len());
            if returned < 8 {
                break;
            }
            let next = first_u64(&buf);
            for rec in RecordIter::new(&buf[8..returned]) {
                let rec = rec?;
                count += 1;
                if !on_record(&rec) {
                    return Ok(count);
                }
            }
            if next == input.start_file_reference_number {
                break;
            }
            input.start_file_reference_number = next;
        }
        Ok(count)
    }

    /// Reads journal records from `start_usn` up to `stop_usn` with `FSCTL_READ_USN_JOURNAL`.
    ///
    /// Returns the USN after the last record read. A gap in the journal returns a Win32 error
    /// with code `ERROR_JOURNAL_ENTRY_DELETED`.
    pub fn read_journal<F>(&self, journal: &JournalInfo, start_usn: i64, stop_usn: i64, mut on_record: F) -> Result<i64, NtfsError>
    where
        F: FnMut(&UsnRecord<'_>) -> bool,
    {
        let mut buf = vec![0u8; BUFFER_SIZE];
        let mut start = start_usn;
        while start < stop_usn {
            let input = ReadUsnJournalDataV0 {
                start_usn: start,
                reason_mask: u32::MAX,
                return_only_on_close: 0,
                timeout: 0,
                bytes_to_wait_for: 0,
                usn_journal_id: journal.journal_id,
            };
            let mut returned = 0u32;
            // SAFETY: `input` and `buf` live for the call and the sizes passed match them.
            // Timeout 0 and BytesToWaitFor 0 make the call return at once.
            let result = unsafe {
                DeviceIoControl(
                    self.raw(),
                    FSCTL_READ_USN_JOURNAL,
                    Some(ptr::from_ref(&input).cast::<c_void>()),
                    size_of::<ReadUsnJournalDataV0>() as u32,
                    Some(buf.as_mut_ptr().cast::<c_void>()),
                    buf.len() as u32,
                    Some(&mut returned),
                    None,
                )
            };
            result.map_err(|e| NtfsError::win32("FSCTL_READ_USN_JOURNAL", self.target(), &e))?;
            let returned = (returned as usize).min(buf.len());
            if returned < 8 {
                break;
            }
            let next = first_u64(&buf) as i64;
            for rec in RecordIter::new(&buf[8..returned]) {
                if !on_record(&rec?) {
                    return Ok(next);
                }
            }
            if returned == 8 || next <= start {
                start = next.max(start);
                break;
            }
            start = next;
        }
        Ok(start)
    }
}
