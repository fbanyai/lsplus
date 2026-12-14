//! Optional on-disk index (`--cache`), kept current from the USN journal.
//!
//! The file is `%LOCALAPPDATA%\lsplus\<volume-serial>.idx`. It holds the index, the journal ID
//! and the next USN. A later run reads the journal from that USN and applies the changes.
//! A changed journal ID or a gap in the journal starts a full rescan.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use bincode::Options as _;
use serde::{Deserialize, Serialize};

use crate::app::build_index;
use crate::index::{is_hard_link_change, Index};
use crate::ntfs::meta::{MetadataSource, OpenByIdSource};
use crate::ntfs::error::ERROR_JOURNAL_ENTRY_DELETED;
use crate::ntfs::usn::JournalInfo;
use crate::ntfs::volume::Volume;

const MAGIC: u64 = 0x5844_4950_4C53_4C00; // "\0LSLPIDX"
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct CacheFile {
    magic: u64,
    version: u32,
    serial: u32,
    journal_id: u64,
    next_usn: i64,
    index: Index,
}

/// Journal records after which an updated index is written back. Below this, the next run
/// reads the same records again from the saved USN, which costs less than a rewrite of the file.
const SAVE_AFTER_RECORDS: u64 = 20_000;

/// What `load_or_build` did, for `--stats`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheOutcome {
    /// The index came from the cache, with this number of journal records applied.
    Loaded { applied: u64, saved: bool },
    /// A full rescan, with the reason.
    Rebuilt(String),
    /// The journal is not active: the index was built, and no cache was written.
    Disabled,
}

/// Time per cache step, for `--stats`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheTimes {
    pub load: Duration,
    pub journal: Duration,
    pub save: Duration,
}

fn options() -> impl bincode::Options {
    bincode::DefaultOptions::new().with_fixint_encoding()
}

/// `%LOCALAPPDATA%\lsplus\<serial>.idx`. Fails when `LOCALAPPDATA` is not set.
pub fn cache_path(serial: u32) -> anyhow::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("LOCALAPPDATA is not set, so --cache has no place for its file"))?;
    Ok(PathBuf::from(base).join("lsplus").join(format!("{serial:08X}.idx")))
}

fn load(path: &Path) -> anyhow::Result<Option<CacheFile>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    // A slice decodes much faster than a reader. The limit stops a damaged length prefix
    // from a huge allocation.
    let cache: CacheFile = options()
        .with_limit(bytes.len() as u64)
        .deserialize(&bytes)
        .with_context(|| format!("cannot decode {}", path.display()))?;
    Ok(Some(cache))
}

fn save(path: &Path, cache: &CacheFile) -> anyhow::Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let tmp = path.with_extension("idx.tmp");
    let file = File::create(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
    let mut w = BufWriter::with_capacity(1 << 20, file);
    options().serialize_into(&mut w, cache).with_context(|| format!("cannot write {}", tmp.display()))?;
    w.flush().with_context(|| format!("cannot write {}", tmp.display()))?;
    drop(w);
    fs::rename(&tmp, path).with_context(|| format!("cannot replace {}", path.display()))
}

/// Checks a loaded cache against the volume and the journal. Returns the reason to rescan.
fn stale_reason(cache: &CacheFile, vol: &Volume, journal: &JournalInfo) -> Option<String> {
    if cache.magic != MAGIC || cache.version != VERSION {
        return Some("the cache format changed".into());
    }
    if cache.serial != vol.info().serial || cache.index.root() != vol.info().root {
        return Some("the cache is for another volume".into());
    }
    if !cache.index.validate() {
        return Some("the cache file is damaged".into());
    }
    if cache.journal_id != journal.journal_id {
        return Some("the USN journal ID changed".into());
    }
    if cache.next_usn < journal.first_usn {
        return Some("the saved USN is no longer in the journal".into());
    }
    if cache.next_usn > journal.next_usn {
        return Some("the saved USN is after the end of the journal".into());
    }
    None
}

/// Returns a current index: from the cache plus the journal, or from a full scan.
/// Writes the cache after a full scan or after many journal records.
pub fn load_or_build(vol: &Volume) -> anyhow::Result<(Index, CacheOutcome, CacheTimes)> {
    let mut times = CacheTimes::default();
    let Some(journal) = vol.query_journal()? else {
        return Ok((build_index(vol)?, CacheOutcome::Disabled, times));
    };
    let path = cache_path(vol.info().serial)?;

    let t = Instant::now();
    let loaded = load(&path);
    times.load = t.elapsed();
    let reason = match loaded {
        Ok(None) => "no cache file".to_string(),
        Err(e) => format!("{e:#}"),
        Ok(Some(mut cache)) => match stale_reason(&cache, vol, &journal) {
            Some(reason) => reason,
            None => {
                let t = Instant::now();
                cache.index.build_record_map();
                match apply_journal(vol, &journal, &mut cache)? {
                    Ok(applied) => {
                        times.journal = t.elapsed();
                        let saved = applied >= SAVE_AFTER_RECORDS;
                        if saved {
                            times.save = compact_and_save(&path, &mut cache);
                        }
                        return Ok((cache.index, CacheOutcome::Loaded { applied, saved }, times));
                    }
                    Err(reason) => reason,
                }
            }
        },
    };

    let mut cache = CacheFile {
        magic: MAGIC,
        version: VERSION,
        serial: vol.info().serial,
        journal_id: journal.journal_id,
        next_usn: journal.next_usn,
        index: build_index(vol)?,
    };
    times.save = compact_and_save(&path, &mut cache);
    Ok((cache.index, CacheOutcome::Rebuilt(reason), times))
}

/// Applies the journal from `cache.next_usn`, then links the index.
/// Returns the number of records, or `Err(reason)` when the cache needs a full rescan
/// (a gap in the journal, or a hard link change that cannot be resolved).
fn apply_journal(vol: &Volume, journal: &JournalInfo, cache: &mut CacheFile) -> anyhow::Result<Result<u64, String>> {
    let mut applied = 0u64;
    let mut apply_err = None;
    let mut link_changes = Vec::new();
    let read = vol.read_journal(journal, cache.next_usn, journal.next_usn, |rec| {
        applied += 1;
        if is_hard_link_change(rec) {
            if let Ok(frn) = u64::try_from(rec.file_id) {
                link_changes.push(frn);
            }
        }
        match cache.index.apply(rec) {
            Ok(()) => true,
            Err(e) => {
                apply_err = Some(e);
                false
            }
        }
    });
    let next = match read {
        Ok(next) => next,
        Err(e) if e.win32_code() == Some(ERROR_JOURNAL_ENTRY_DELETED) => {
            return Ok(Err("journal records after the saved USN were deleted".to_string()));
        }
        Err(e) => return Err(e.into()),
    };
    if let Some(e) = apply_err {
        return Err(anyhow!(e).context("cannot apply the USN journal to the cache"));
    }
    if let Err(reason) = resolve_link_changes(vol, cache, link_changes)? {
        return Ok(Err(reason));
    }
    cache.index.link();
    cache.next_usn = next;
    Ok(Ok(applied))
}

/// A hard link change record names the link that was added or removed, not the links that
/// remain. For each such file, read one current link from the file system. A file that is
/// gone keeps its entry until its delete record.
///
/// Returns `Err(reason)` when a file still exists but its link cannot be read: the cache
/// cannot know its name, so it needs a full rescan.
fn resolve_link_changes(vol: &Volume, cache: &mut CacheFile, mut frns: Vec<u64>) -> anyhow::Result<Result<(), String>> {
    if frns.is_empty() {
        return Ok(Ok(()));
    }
    frns.sort_unstable();
    frns.dedup();
    let src = match OpenByIdSource::new(&vol.info().root) {
        Ok(src) => src,
        Err(e) => return Ok(Err(format!("cannot resolve hard link changes: {e}"))),
    };
    for frn in frns {
        match src.current_link(frn) {
            Some((parent, name)) => {
                cache.index.relink(frn, parent, &name)?;
            }
            None if src.fetch(frn).is_some() => {
                return Ok(Err("cannot read the current name of a hard-linked file".to_string()));
            }
            None => {}
        }
    }
    Ok(Ok(()))
}

/// Compacts the index when more than 10% of its slots are dead, then saves it.
/// A failed save is a warning: the search can continue without the cache.
fn compact_and_save(path: &Path, cache: &mut CacheFile) -> Duration {
    let t = Instant::now();
    if cache.index.dead_count() * 10 > cache.index.len() {
        cache.index.compact();
    }
    if let Err(e) = save(path, cache) {
        eprintln!("lsplus: warning: the cache was not saved: {e:#}");
    }
    t.elapsed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::attr;

    fn sample_cache() -> CacheFile {
        let mut index = Index::new(r"C:\");
        index.push((1 << 48) | 100, (5 << 48) | 5, attr::DIRECTORY, "dir").unwrap();
        index.push((1 << 48) | 101, (1 << 48) | 100, attr::ARCHIVE, "file.txt").unwrap();
        index.link();
        CacheFile { magic: MAGIC, version: VERSION, serial: 7, journal_id: 9, next_usn: 1234, index }
    }

    #[test]
    fn round_trips_through_a_file() {
        let dir = std::env::temp_dir().join(format!("lsplus-cache-{}", std::process::id()));
        let path = dir.join("0000000A.idx");
        save(&path, &sample_cache()).unwrap();
        let mut back = load(&path).unwrap().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!((back.magic, back.version, back.serial, back.journal_id, back.next_usn), (MAGIC, VERSION, 7, 9, 1234));
        assert!(back.index.validate());
        back.index.link();
        assert_eq!(back.index.find((1 << 48) | 101), Some(1));
        let mut p = String::new();
        crate::index::PathResolver::new(&back.index).full_path(1, &mut p);
        assert_eq!(p, r"C:\dir\file.txt");
    }

    #[test]
    fn missing_file_is_none_and_damaged_file_is_an_error() {
        let dir = std::env::temp_dir().join(format!("lsplus-cache-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(load(&dir.join("none.idx")).unwrap().is_none());
        let bad = dir.join("bad.idx");
        fs::write(&bad, [0xFFu8; 64]).unwrap();
        let result = load(&bad);
        fs::remove_dir_all(&dir).unwrap();
        assert!(result.is_err(), "a huge length prefix must fail, not allocate");
    }

    #[test]
    fn cache_path_uses_serial_in_hex() {
        if std::env::var_os("LOCALAPPDATA").is_some() {
            let p = cache_path(0xAB12).unwrap();
            assert!(p.ends_with(r"lsplus\0000AB12.idx"), "{}", p.display());
        }
    }
}
