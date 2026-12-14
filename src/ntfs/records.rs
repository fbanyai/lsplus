//! Parser for `USN_RECORD_V2` and `USN_RECORD_V3` buffers.
//!
//! This file has no `unsafe` code: it reads little-endian fields with bounds checks.

use super::error::NtfsError;

pub const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
pub const USN_REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
pub const USN_REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
pub const USN_REASON_HARD_LINK_CHANGE: u32 = 0x0001_0000;

const MIN_HEADER: usize = 8;
const V2_HEADER: usize = 60;
const V3_HEADER: usize = 76;

/// One parsed USN record. V2 file IDs are widened to 128 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsnRecord<'a> {
    pub major_version: u16,
    pub file_id: u128,
    pub parent_id: u128,
    pub usn: i64,
    pub reason: u32,
    pub attributes: u32,
    /// The raw file name: UTF-16LE bytes, not validated.
    pub name_utf16le: &'a [u8],
}

impl UsnRecord<'_> {
    /// The file name as UTF-8. Invalid UTF-16 becomes U+FFFD.
    pub fn name_lossy(&self) -> String {
        let mut s = String::with_capacity(self.name_utf16le.len() / 2);
        decode_utf16le_into(self.name_utf16le, &mut s);
        s
    }
}

/// Appends UTF-16LE `bytes` to `out` as UTF-8. Lone surrogates become U+FFFD.
pub fn decode_utf16le_into(bytes: &[u8], out: &mut String) {
    let units = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    out.reserve(bytes.len() / 2);
    for r in char::decode_utf16(units) {
        out.push(r.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

fn u128_at(b: &[u8], at: usize) -> u128 {
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[at..at + 16]);
    u128::from_le_bytes(a)
}

fn bad(offset: usize, reason: &'static str) -> NtfsError {
    NtfsError::BadRecord { offset, reason }
}

/// Parses the record that starts at `offset` in `buf`.
///
/// Returns the record (or `None` for a version that has no name, such as V4)
/// and the record length, which is the step to the next record.
pub fn parse_record(buf: &[u8], offset: usize) -> Result<(Option<UsnRecord<'_>>, usize), NtfsError> {
    let rest = buf.get(offset..).ok_or_else(|| bad(offset, "offset past end of buffer"))?;
    if rest.len() < MIN_HEADER {
        return Err(bad(offset, "truncated record header"));
    }
    let len = u32_at(rest, 0) as usize;
    if len < MIN_HEADER {
        return Err(bad(offset, "record length too small"));
    }
    if len > rest.len() {
        return Err(bad(offset, "record length past end of buffer"));
    }
    let rec = &rest[..len];
    let major = u16_at(rec, 4);
    let (header, file_id, parent_id, usn, reason, attributes, name_len, name_off) = match major {
        2 => {
            if len < V2_HEADER {
                return Err(bad(offset, "V2 record shorter than its header"));
            }
            (
                V2_HEADER,
                u128::from(u64_at(rec, 8)),
                u128::from(u64_at(rec, 16)),
                u64_at(rec, 24) as i64,
                u32_at(rec, 40),
                u32_at(rec, 52),
                usize::from(u16_at(rec, 56)),
                usize::from(u16_at(rec, 58)),
            )
        }
        3 => {
            if len < V3_HEADER {
                return Err(bad(offset, "V3 record shorter than its header"));
            }
            (
                V3_HEADER,
                u128_at(rec, 8),
                u128_at(rec, 24),
                u64_at(rec, 40) as i64,
                u32_at(rec, 56),
                u32_at(rec, 68),
                usize::from(u16_at(rec, 72)),
                usize::from(u16_at(rec, 74)),
            )
        }
        _ => return Ok((None, len)),
    };
    if name_len % 2 != 0 {
        return Err(bad(offset, "odd file name length"));
    }
    if name_off < header {
        return Err(bad(offset, "file name overlaps the header"));
    }
    let name = rec
        .get(name_off..name_off + name_len)
        .ok_or_else(|| bad(offset, "file name outside the record"))?;
    Ok((
        Some(UsnRecord {
            major_version: major,
            file_id,
            parent_id,
            usn,
            reason,
            attributes,
            name_utf16le: name,
        }),
        len,
    ))
}

/// Iterates over the records in a buffer. After the first error, it stops.
pub struct RecordIter<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> RecordIter<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
}

impl<'a> Iterator for RecordIter<'a> {
    type Item = Result<UsnRecord<'a>, NtfsError>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.pos < self.buf.len() {
            match parse_record(self.buf, self.pos) {
                Ok((rec, len)) => {
                    self.pos += len;
                    if let Some(r) = rec {
                        return Some(Ok(r));
                    }
                }
                Err(e) => {
                    self.pos = self.buf.len();
                    return Some(Err(e));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hand-written `USN_RECORD_V2` for "ab", 64 bytes.
    const V2_FIXTURE: [u8; 64] = [
        0x40, 0x00, 0x00, 0x00, // RecordLength = 64
        0x02, 0x00, 0x00, 0x00, // MajorVersion 2, MinorVersion 0
        0x23, 0x01, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, // FileReferenceNumber
        0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x00, // ParentFileReferenceNumber
        0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // Usn = 0x1000
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // TimeStamp
        0x00, 0x01, 0x00, 0x00, // Reason = FILE_CREATE
        0x00, 0x00, 0x00, 0x00, // SourceInfo
        0x00, 0x00, 0x00, 0x00, // SecurityId
        0x20, 0x00, 0x00, 0x00, // FileAttributes = ARCHIVE
        0x04, 0x00, // FileNameLength = 4
        0x3C, 0x00, // FileNameOffset = 60
        0x61, 0x00, 0x62, 0x00, // "ab"
    ];

    /// Hand-written `USN_RECORD_V3` for "c" with a 128-bit file ID, 80 bytes.
    const V3_FIXTURE: [u8; 80] = [
        0x50, 0x00, 0x00, 0x00, // RecordLength = 80
        0x03, 0x00, 0x00, 0x00, // MajorVersion 3, MinorVersion 0
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, // FileReferenceNumber (low)
        0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x10, // FileReferenceNumber (high)
        0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x00, // ParentFileReferenceNumber (low)
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // ParentFileReferenceNumber (high)
        0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // Usn = 0x2000
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // TimeStamp
        0x00, 0x02, 0x00, 0x00, // Reason = FILE_DELETE
        0x00, 0x00, 0x00, 0x00, // SourceInfo
        0x00, 0x00, 0x00, 0x00, // SecurityId
        0x10, 0x00, 0x00, 0x00, // FileAttributes = DIRECTORY
        0x02, 0x00, // FileNameLength = 2
        0x4C, 0x00, // FileNameOffset = 76
        0x63, 0x00, // "c"
        0x00, 0x00, // padding
    ];

    /// Builds a V2 record with 8-byte alignment, like the kernel does.
    fn v2(frn: u64, parent: u64, name: &[u16]) -> Vec<u8> {
        let name_bytes = name.len() * 2;
        let len = (V2_HEADER + name_bytes + 7) & !7;
        let mut b = vec![0u8; len];
        b[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        b[4..6].copy_from_slice(&2u16.to_le_bytes());
        b[8..16].copy_from_slice(&frn.to_le_bytes());
        b[16..24].copy_from_slice(&parent.to_le_bytes());
        b[52..56].copy_from_slice(&0x20u32.to_le_bytes());
        b[56..58].copy_from_slice(&(name_bytes as u16).to_le_bytes());
        b[58..60].copy_from_slice(&(V2_HEADER as u16).to_le_bytes());
        for (i, u) in name.iter().enumerate() {
            b[V2_HEADER + i * 2..V2_HEADER + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        b
    }

    #[test]
    fn parses_v2_fixture() {
        let (rec, len) = parse_record(&V2_FIXTURE, 0).unwrap();
        let rec = rec.unwrap();
        assert_eq!(len, 64);
        assert_eq!(rec.major_version, 2);
        assert_eq!(rec.file_id, 0x0001_0000_0000_0123);
        assert_eq!(rec.parent_id, 0x0005_0000_0000_0005);
        assert_eq!(rec.usn, 0x1000);
        assert_eq!(rec.reason, 0x100);
        assert_eq!(rec.attributes, 0x20);
        assert_eq!(rec.name_lossy(), "ab");
    }

    #[test]
    fn parses_v3_fixture_with_128_bit_ids() {
        let (rec, len) = parse_record(&V3_FIXTURE, 0).unwrap();
        let rec = rec.unwrap();
        assert_eq!(len, 80);
        assert_eq!(rec.major_version, 3);
        assert_eq!(rec.file_id, 0x100F_0E0D_0C0B_0A09_0807_0605_0403_0201);
        assert!(u64::try_from(rec.file_id).is_err(), "high bits must survive");
        assert_eq!(rec.parent_id, 0x0005_0000_0000_0005);
        assert_eq!(rec.usn, 0x2000);
        assert_eq!(rec.reason, USN_REASON_FILE_DELETE);
        assert_eq!(rec.attributes, 0x10);
        assert_eq!(rec.name_lossy(), "c");
    }

    #[test]
    fn iterates_mixed_versions_and_skips_unknown() {
        let mut buf = V2_FIXTURE.to_vec();
        // A V4 record (no name): length 16, version 4. The iterator must skip it.
        let mut v4 = vec![0u8; 16];
        v4[0] = 16;
        v4[4] = 4;
        buf.extend_from_slice(&v4);
        buf.extend_from_slice(&V3_FIXTURE);
        let names: Vec<String> = RecordIter::new(&buf).map(|r| r.unwrap().name_lossy()).collect();
        assert_eq!(names, ["ab", "c"]);
    }

    #[test]
    fn invalid_utf16_becomes_replacement_char() {
        let rec_bytes = v2(1, 5, &[0xD800, u16::from(b'x')]);
        let (rec, _) = parse_record(&rec_bytes, 0).unwrap();
        assert_eq!(rec.unwrap().name_lossy(), "\u{FFFD}x");
    }

    #[test]
    fn non_ascii_name_round_trips() {
        let name: Vec<u16> = "Öl-数据-😀".encode_utf16().collect();
        let rec_bytes = v2(1, 5, &name);
        let (rec, len) = parse_record(&rec_bytes, 0).unwrap();
        assert_eq!(len % 8, 0);
        assert_eq!(rec.unwrap().name_lossy(), "Öl-数据-😀");
    }

    #[test]
    fn rejects_zero_length_record() {
        let buf = [0u8; 64];
        let mut it = RecordIter::new(&buf);
        assert!(matches!(it.next(), Some(Err(NtfsError::BadRecord { offset: 0, .. }))));
        assert!(it.next().is_none(), "the iterator must stop after an error");
    }

    #[test]
    fn rejects_length_past_buffer() {
        let mut buf = V2_FIXTURE.to_vec();
        buf[0] = 0x80;
        assert!(parse_record(&buf, 0).is_err());
    }

    #[test]
    fn rejects_truncated_header() {
        assert!(parse_record(&V2_FIXTURE[..6], 0).is_err());
        let mut short = V2_FIXTURE.to_vec();
        short[0] = 40; // shorter than the V2 header
        assert!(parse_record(&short[..40], 0).is_err());
    }

    #[test]
    fn rejects_name_outside_record() {
        let mut buf = V2_FIXTURE.to_vec();
        buf[56] = 0x40; // FileNameLength = 64
        assert!(parse_record(&buf, 0).is_err());
        let mut odd = V2_FIXTURE.to_vec();
        odd[56] = 3;
        assert!(parse_record(&odd, 0).is_err());
        let mut overlap = V2_FIXTURE.to_vec();
        overlap[58] = 8;
        assert!(parse_record(&overlap, 0).is_err());
    }

    #[test]
    fn error_reports_absolute_offset() {
        let mut buf = V2_FIXTURE.to_vec();
        buf.extend_from_slice(&[0u8; 8]);
        let results: Vec<_> = RecordIter::new(&buf).collect();
        assert_eq!(results.len(), 2);
        assert!(matches!(results[1], Err(NtfsError::BadRecord { offset: 64, .. })));
    }
}
