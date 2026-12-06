//! Fixed-size ring buffer file of position records.
//!
//! Layout (all integers little-endian):
//!
//! ```text
//! offset 0   header (32 bytes)
//!            [0..8)   magic  b"ADSBRNG1"
//!            [8..16)  u64    capacity  (number of record slots)
//!            [16..24) u64    next      (slot the next record will be written to)
//!            [24..32) u64    filled    (slots holding data, saturates at capacity)
//! offset 32  capacity × record (16 bytes each)
//!            [0..4)   u32    unix time, seconds
//!            [4..8)   f32    latitude, degrees
//!            [8..12)  f32    longitude, degrees
//!            [12..16) f32    geometric altitude, metres
//! ```
//!
//! The header is rewritten periodically and on shutdown. If the process dies
//! before the header catches up, [`RingWriter::open`] scans forward from the
//! stored `next` for records newer than the one before it, so no data is
//! overwritten on restart.

use anyhow::{Context, Result, bail, ensure};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::FileExt;
use std::path::Path;

pub const MAGIC: [u8; 8] = *b"ADSBRNG1";
pub const HEADER_SIZE: u64 = 32;
pub const RECORD_SIZE: u64 = 16;

/// Sanity bounds used to reject torn or garbage records.
const MIN_ALT_M: f32 = -1_000.0;
const MAX_ALT_M: f32 = 30_000.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Record {
    pub time: u32,
    pub lat: f32,
    pub lon: f32,
    pub alt_m: f32,
}

impl Record {
    pub fn to_bytes(&self) -> [u8; RECORD_SIZE as usize] {
        let mut b = [0u8; RECORD_SIZE as usize];
        b[0..4].copy_from_slice(&self.time.to_le_bytes());
        b[4..8].copy_from_slice(&self.lat.to_le_bytes());
        b[8..12].copy_from_slice(&self.lon.to_le_bytes());
        b[12..16].copy_from_slice(&self.alt_m.to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8; RECORD_SIZE as usize]) -> Self {
        let word = |i: usize| [b[i], b[i + 1], b[i + 2], b[i + 3]];
        Record {
            time: u32::from_le_bytes(word(0)),
            lat: f32::from_le_bytes(word(4)),
            lon: f32::from_le_bytes(word(8)),
            alt_m: f32::from_le_bytes(word(12)),
        }
    }

    /// True if every field is in a physically possible range. Empty (zeroed)
    /// slots fail because their time is 0.
    pub fn is_plausible(&self) -> bool {
        self.time != 0
            && self.lat.is_finite()
            && self.lon.is_finite()
            && self.alt_m.is_finite()
            && (-90.0..=90.0).contains(&self.lat)
            && (-180.0..=180.0).contains(&self.lon)
            && (MIN_ALT_M..=MAX_ALT_M).contains(&self.alt_m)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Header {
    pub capacity: u64,
    pub next: u64,
    pub filled: u64,
}

impl Header {
    pub fn to_bytes(&self) -> [u8; HEADER_SIZE as usize] {
        let mut b = [0u8; HEADER_SIZE as usize];
        b[0..8].copy_from_slice(&MAGIC);
        b[8..16].copy_from_slice(&self.capacity.to_le_bytes());
        b[16..24].copy_from_slice(&self.next.to_le_bytes());
        b[24..32].copy_from_slice(&self.filled.to_le_bytes());
        b
    }

    /// Parses and validates a header. Returns `None` if the magic is wrong or
    /// the fields contradict each other.
    pub fn from_bytes(b: &[u8; HEADER_SIZE as usize]) -> Option<Self> {
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let h = Header {
            capacity: u64_at(8),
            next: u64_at(16),
            filled: u64_at(24),
        };
        (b[0..8] == MAGIC && h.capacity > 0 && h.next < h.capacity && h.filled <= h.capacity)
            .then_some(h)
    }

    pub fn file_len(&self) -> u64 {
        HEADER_SIZE + self.capacity * RECORD_SIZE
    }
}

fn read_header(file: &File) -> Result<Header> {
    let mut b = [0u8; HEADER_SIZE as usize];
    file.read_exact_at(&mut b, 0).context("reading header")?;
    Header::from_bytes(&b).context("not a valid ring file (bad header)")
}

fn slot_offset(slot: u64) -> u64 {
    HEADER_SIZE + slot * RECORD_SIZE
}

/// Appends records to a ring file, overwriting the oldest once full.
pub struct RingWriter {
    file: File,
    header: Header,
    dirty: bool,
}

impl RingWriter {
    /// Opens an existing ring file and resumes where it left off, or creates a
    /// new one with `capacity` slots. Takes an exclusive lock so two
    /// recorders cannot write the same file.
    pub fn open(path: &Path, capacity: Option<u64>) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        file.try_lock()
            .with_context(|| format!("{} is in use by another recorder", path.display()))?;

        let header = if file.metadata()?.len() == 0 {
            let capacity = capacity.context("new ring file: --records is required")?;
            ensure!(capacity > 0, "--records must be greater than 0");
            let header = Header { capacity, next: 0, filled: 0 };
            file.set_len(header.file_len())?;
            file.write_all_at(&header.to_bytes(), 0)?;
            file.sync_all()?;
            header
        } else {
            let header = read_header(&file)?;
            if let Some(c) = capacity.filter(|&c| c != header.capacity) {
                bail!(
                    "{} holds {} records but --records is {c}; use another file or omit --records",
                    path.display(),
                    header.capacity
                );
            }
            // Restore the full size if the file was truncated.
            if file.metadata()?.len() != header.file_len() {
                file.set_len(header.file_len())?;
            }
            recover(&file, header)?
        };
        let dirty = header != read_header(&file)?;

        Ok(RingWriter { file, header, dirty })
    }

    pub fn header(&self) -> Header {
        self.header
    }

    /// Writes one record into the next slot. The header is updated in memory
    /// only; call [`flush_header`](Self::flush_header) to persist it.
    pub fn push(&mut self, rec: &Record) -> io::Result<()> {
        self.file.write_all_at(&rec.to_bytes(), slot_offset(self.header.next))?;
        self.header.next = (self.header.next + 1) % self.header.capacity;
        self.header.filled = (self.header.filled + 1).min(self.header.capacity);
        self.dirty = true;
        Ok(())
    }

    /// Writes the header to the file if it changed. It does not fsync: the
    /// page cache survives a crash of the process, and restart recovery
    /// handles a header that lags behind the data.
    pub fn flush_header(&mut self) -> io::Result<()> {
        if self.dirty {
            self.file.write_all_at(&self.header.to_bytes(), 0)?;
            self.dirty = false;
        }
        Ok(())
    }

    /// Persists the header and flushes everything to disk.
    pub fn close(mut self) -> io::Result<()> {
        self.flush_header()?;
        self.file.sync_all()
    }
}

/// Moves `next` past any records written after the header was last saved.
/// Records from the previous lap are older than the last one written, so the
/// scan stops at the first slot that is empty, implausible or older.
fn recover(file: &File, header: Header) -> Result<Header> {
    let read_slot = |slot: u64| -> io::Result<Record> {
        let mut b = [0u8; RECORD_SIZE as usize];
        file.read_exact_at(&mut b, slot_offset(slot))?;
        Ok(Record::from_bytes(&b))
    };
    let cap = header.capacity;
    let mut h = header;
    let mut prev_time = if h.filled > 0 {
        read_slot((h.next + cap - 1) % cap)?.time
    } else {
        0
    };
    for _ in 0..cap {
        let rec = read_slot(h.next)?;
        if !rec.is_plausible() || rec.time < prev_time {
            break;
        }
        prev_time = rec.time;
        h.next = (h.next + 1) % cap;
        h.filled = (h.filled + 1).min(cap);
    }
    Ok(h)
}

/// Reads every plausible record of a ring file, oldest first.
///
/// Safe to use on a file that is being written or is damaged: the header is
/// validated, reads stop at the end of the file, and records with
/// out-of-range values (torn writes, garbage) are skipped.
pub fn read_records(path: &Path) -> Result<impl Iterator<Item = Record>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let header = read_header(&file)?;
    let available = file.metadata()?.len().saturating_sub(HEADER_SIZE) / RECORD_SIZE;
    let slots = header.capacity.min(available);
    let start = if header.next < slots { header.next } else { 0 };

    let file = std::rc::Rc::new(file);
    let newer = read_slots(file.clone(), start, slots);
    let older = read_slots(file, 0, start);
    Ok(newer.chain(older).filter(Record::is_plausible))
}

/// Iterates slots `[from, to)` with positioned reads in large chunks, ending
/// early at EOF or on a read error.
fn read_slots(file: std::rc::Rc<File>, from: u64, to: u64) -> impl Iterator<Item = Record> {
    const CHUNK_RECORDS: u64 = 4096;
    let rec_len = RECORD_SIZE as usize;
    (from..to)
        .step_by(CHUNK_RECORDS as usize)
        .map(move |first| {
            let count = CHUNK_RECORDS.min(to - first) as usize;
            let mut buf = vec![0u8; count * rec_len];
            let got = read_up_to(&file, &mut buf, slot_offset(first));
            buf.truncate(got - got % rec_len);
            (buf, got == count * rec_len)
        })
        .scan(true, |more, (buf, complete)| {
            let keep_going = *more;
            *more = complete;
            keep_going.then_some(buf)
        })
        .flat_map(move |buf| {
            buf.chunks_exact(rec_len)
                .map(|c| Record::from_bytes(c.try_into().unwrap()))
                .collect::<Vec<_>>()
        })
}

/// Fills `buf` from `offset`, returning how many bytes were read before EOF.
fn read_up_to(file: &File, buf: &mut [u8], offset: u64) -> usize {
    let mut got = 0;
    while got < buf.len() {
        match file.read_at(&mut buf[got..], offset + got as u64) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => {
                eprintln!("read error: {e}");
                break;
            }
        }
    }
    got
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(time: u32) -> Record {
        Record { time, lat: 37.5, lon: -122.0, alt_m: 1000.0 + time as f32 }
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("adsb-ring-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn times(path: &Path) -> Vec<u32> {
        read_records(path).unwrap().map(|r| r.time).collect()
    }

    #[test]
    fn record_round_trip() {
        let r = rec(1_700_000_000);
        assert_eq!(Record::from_bytes(&r.to_bytes()), r);
    }

    #[test]
    fn wraps_and_resumes() {
        let p = tmp("wrap");
        let mut w = RingWriter::open(&p, Some(4)).unwrap();
        (1..=6).for_each(|t| w.push(&rec(t)).unwrap());
        w.close().unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), HEADER_SIZE + 4 * RECORD_SIZE);
        assert_eq!(times(&p), vec![3, 4, 5, 6]);

        let mut w = RingWriter::open(&p, None).unwrap();
        assert_eq!(w.header(), Header { capacity: 4, next: 2, filled: 4 });
        w.push(&rec(7)).unwrap();
        w.close().unwrap();
        assert_eq!(times(&p), vec![4, 5, 6, 7]);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn recovers_stale_header() {
        let p = tmp("stale");
        let mut w = RingWriter::open(&p, Some(5)).unwrap();
        (1..=7).for_each(|t| w.push(&rec(t)).unwrap());
        w.close().unwrap();
        // Simulate a crash: two more records land but the header is not saved.
        let mut w = RingWriter::open(&p, None).unwrap();
        w.push(&rec(8)).unwrap();
        w.push(&rec(9)).unwrap();
        drop(w);
        let w = RingWriter::open(&p, None).unwrap();
        assert_eq!(w.header().next, 4);
        w.close().unwrap();
        assert_eq!(times(&p), vec![5, 6, 7, 8, 9]);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn rejects_capacity_mismatch() {
        let p = tmp("mismatch");
        RingWriter::open(&p, Some(3)).unwrap().close().unwrap();
        assert!(RingWriter::open(&p, Some(4)).is_err());
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn reader_tolerates_damage() {
        let p = tmp("damage");
        let mut w = RingWriter::open(&p, Some(10)).unwrap();
        (1..=10).for_each(|t| w.push(&rec(t)).unwrap());
        w.close().unwrap();
        let f = OpenOptions::new().write(true).open(&p).unwrap();
        // Garbage in slot 2, then cut the file in the middle of slot 7.
        f.write_all_at(&[0xff; 16], slot_offset(2)).unwrap();
        f.set_len(slot_offset(7) + 5).unwrap();
        assert_eq!(times(&p), vec![1, 2, 4, 5, 6, 7]);
        // A bad header is an error, not a panic.
        f.write_all_at(b"garbage!", 0).unwrap();
        assert!(read_records(&p).is_err());
        std::fs::remove_file(&p).unwrap();
    }
}
