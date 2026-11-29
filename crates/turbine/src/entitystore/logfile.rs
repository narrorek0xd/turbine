//! Xodus log: `.xd` files, pages with xxHash64 footers, loggables and
//! `startup-metadata` (Java: `jetbrains.exodus.log`).
//!
//! # Address space
//!
//! The log is one address space split into files of `file_size` bytes; a
//! file's name is its start address / 1024 in base32. Every file is a
//! sequence of pages of `page_size` bytes whose last 8 bytes hold the
//! xxHash64 (seed [`HASH_SEED`], big-endian) of the rest of the page. Those
//! footers are part of the address space but carry no record bytes: a record
//! that reaches the footer continues at the start of the next page. Records
//! never cross a file boundary.
//!
//! # Records ("loggables")
//!
//! `type ^ 0x80`, then (except for the two special types) a varint
//! structure id, a varint data length and the data. Type `0` (one byte
//! `0x80`) is padding; type `0x7F` (`0xFF` + 8 bytes) carries the xxHash64 of
//! the page prefix before it and makes a partially written page verifiable.

pub(crate) mod metadata;
mod mmap;
#[cfg(test)]
mod tests;
mod writer;

pub(crate) use metadata::StartupMetadata;
pub(crate) use writer::LogWriter;

use super::codec::read_varint;
use super::config::EnvConfig;
use super::error::{Error, Result};
use arc_swap::ArcSwap;
use bytes::{Bytes, BytesMut};
use memmap2::Mmap;
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// xxHash64 seed of page footers, hash-code loggables and startup metadata
/// (`BufferedDataWriter.XX_HASH_SEED`).
pub(crate) const HASH_SEED: u64 = 0xA_DEF1_279A;
/// Size of a page footer / hash in bytes.
pub(crate) const HASH_SIZE: u64 = 8;
/// Log files start at multiples of this (`LogUtil.LOG_BLOCK_ALIGNMENT`).
pub(crate) const LOG_BLOCK_ALIGNMENT: u64 = 1024;
/// Padding loggable type (`NullLoggable.TYPE`).
pub(crate) const NULL_TYPE: u8 = 0;
/// `DatabaseRoot` loggable type.
pub(crate) const DATABASE_ROOT_TYPE: u8 = 1;
/// Hash-code loggable type (`HashCodeLoggable.TYPE`).
pub(crate) const HASH_CODE_TYPE: u8 = 0x7f;
/// Length of a hash-code loggable: type byte + 8-byte hash.
const HASH_CODE_LOGGABLE_LEN: u64 = 1 + HASH_SIZE;

const NAME_ALPHABET: &[u8; 32] = b"0123456789abcdefghijklmnopqrstuv";
const NAME_LEN: usize = 11;
const EXTENSION: &str = ".xd";

/// File name of the log file starting at `address` (`LogUtil.getLogFilename`).
///
/// # Panics
/// If `address` is not a multiple of [`LOG_BLOCK_ALIGNMENT`].
pub(crate) fn log_file_name(address: u64) -> String {
    assert_eq!(
        address % LOG_BLOCK_ALIGNMENT,
        0,
        "unaligned log file address"
    );
    let mut a = address / LOG_BLOCK_ALIGNMENT;
    let mut name = [b'0'; NAME_LEN];
    for c in name.iter_mut().rev() {
        *c = NAME_ALPHABET[(a & 0x1f) as usize];
        a >>= 5;
    }
    format!("{}{EXTENSION}", std::str::from_utf8(&name).unwrap())
}

/// Start address of a log file from its name (`LogUtil.getAddress`), or
/// `None` if `name` is not a log file name.
pub(crate) fn parse_log_file_name(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(EXTENSION)?;
    if stem.len() != NAME_LEN {
        return None;
    }
    let mut a: u64 = 0;
    for c in stem.bytes() {
        let digit = NAME_ALPHABET.iter().position(|&x| x == c)? as u64;
        a = (a << 5) | digit;
    }
    a.checked_mul(LOG_BLOCK_ALIGNMENT)
}

/// Page/file geometry and the footer-aware address arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Geometry {
    /// Page size in bytes (power of two).
    pub page_size: u64,
    /// File size in bytes (multiple of the page size).
    pub file_size: u64,
}

impl Geometry {
    fn new(page_size: u64, file_size: u64) -> Result<Self> {
        if !page_size.is_power_of_two() || page_size < 2 * (HASH_CODE_LOGGABLE_LEN + HASH_SIZE) {
            return Err(Error::Corrupted(format!("invalid page size {page_size}")));
        }
        if file_size == 0
            || !file_size.is_multiple_of(page_size)
            || !file_size.is_multiple_of(LOG_BLOCK_ALIGNMENT)
        {
            return Err(Error::Corrupted(format!(
                "file size {file_size} is not a multiple of the page size {page_size}"
            )));
        }
        Ok(Self {
            page_size,
            file_size,
        })
    }

    /// Bytes of record data per page (page minus footer).
    pub fn chunk(&self) -> u64 {
        self.page_size - HASH_SIZE
    }

    /// Start address of the page containing `address`.
    pub fn page_of(&self, address: u64) -> u64 {
        address & !(self.page_size - 1)
    }

    /// Start address of the file containing `address`.
    pub fn file_of(&self, address: u64) -> u64 {
        address - address % self.file_size
    }

    /// `address` moved past a footer if it points into one
    /// (what Java's `DataIterator.getAddress` reports).
    pub fn normalize(&self, address: u64) -> u64 {
        if address - self.page_of(address) >= self.chunk() {
            self.page_of(address) + self.page_size
        } else {
            address
        }
    }

    /// `address + offset` counting only record bytes, i.e. skipping footers
    /// (`Log.adjustLoggableAddress`).
    pub fn adjust(&self, address: u64, offset: u64) -> u64 {
        let page = self.page_of(address);
        let written = address - page + offset;
        page + written + (written / self.chunk()) * HASH_SIZE
    }
}

/// One record read from the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Loggable {
    /// Address of the type byte.
    pub address: u64,
    /// Loggable type (`0..=0x7F`).
    pub kind: u8,
    /// Structure (tree) id; `0` for null, hash-code and database-root records.
    pub structure_id: u32,
    /// Record payload. Zero-copy slice of the cached page when the payload
    /// lies within one page.
    pub data: Bytes,
    /// Address just past the record (Java: `Loggable.end()`).
    pub end: u64,
}

impl Loggable {
    /// Padding record.
    pub fn is_null(&self) -> bool {
        self.kind == NULL_TYPE
    }

    /// Bytes of the record without page footers (Java: `Loggable.length()`),
    /// the unit of the GC utilization profile.
    pub fn length(&self) -> u64 {
        match self.kind {
            NULL_TYPE => 1,
            HASH_CODE_TYPE => HASH_CODE_LOGGABLE_LEN,
            _ => {
                let n = self.data.len() as u64;
                1 + super::codec::varint_len(u64::from(self.structure_id)) as u64
                    + super::codec::varint_len(n) as u64
                    + n
            }
        }
    }

    /// Hash-code record.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_hash_code(&self) -> bool {
        self.kind == HASH_CODE_TYPE
    }
}

/// An open `.xd` file.
#[derive(Debug)]
pub(crate) struct LogFile {
    file: File,
    /// Bytes on disk (grows for the file being written).
    len: AtomicU64,
    /// Present for immutable (non-last) files.
    map: Option<Mmap>,
}

impl LogFile {
    /// Opens `path` for reading; maps it if it is immutable.
    fn open(path: &Path, immutable: bool) -> Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let map = if immutable && len > 0 {
            Some(mmap::map_immutable(&file)?)
        } else {
            None
        };
        Ok(Self {
            file,
            len: AtomicU64::new(len),
            map,
        })
    }
}

impl LogFile {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if let Some(map) = &self.map {
            let start = offset as usize;
            let src = map.get(start..start + buf.len()).ok_or_else(|| {
                Error::Corrupted(format!("read past end of mapped file at {offset}"))
            })?;
            buf.copy_from_slice(src);
            return Ok(());
        }
        read_exact_at(&self.file, buf, offset)
    }
}

#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> Result<()> {
    use std::os::unix::fs::FileExt;
    Ok(file.read_exact_at(buf, offset)?)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Read side of the log: file set, page cache with hash verification and
/// record parsing.
///
/// All state that the writer changes is published without locks: the file
/// map and the partially written tail page through `ArcSwap`, the high
/// address through an atomic. A snapshot only reads addresses below its own
/// `DatabaseRoot`, which were published before the snapshot was.
pub(crate) struct LogReader {
    dir: PathBuf,
    geometry: Geometry,
    files: ArcSwap<BTreeMap<u64, Arc<LogFile>>>,
    metadata: Option<StartupMetadata>,
    /// End of the readable data.
    high_address: AtomicU64,
    /// Record bytes of the partially written last page, if any.
    tail: ArcSwap<Option<(u64, Bytes)>>,
    /// Verified page contents (footer stripped), keyed by page address.
    cache: quick_cache::sync::Cache<u64, Bytes>,
}

impl std::fmt::Debug for LogReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogReader")
            .field("dir", &self.dir)
            .field("geometry", &self.geometry)
            .field("files", &self.files.load().keys().collect::<Vec<_>>())
            .field("high_address", &self.high_address())
            .finish_non_exhaustive()
    }
}

impl LogReader {
    /// Opens the log in `dir` for reading. Writes nothing.
    ///
    /// Page and file size come from `startup-metadata` when present,
    /// otherwise from `config`. A partially written last page (crash) is
    /// accepted up to its last valid hash-code loggable.
    pub fn open(dir: &Path, config: &EnvConfig) -> Result<Self> {
        let mut addresses = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if let Some(addr) = entry.file_name().to_str().and_then(parse_log_file_name) {
                addresses.push(addr);
            }
        }
        addresses.sort_unstable();

        let metadata = StartupMetadata::read(dir)?;
        let geometry = match &metadata {
            Some(m) => {
                if m.environment_format_version != metadata::ENVIRONMENT_FORMAT_VERSION {
                    return Err(Error::Unsupported(format!(
                        "environment format version {} (expected {})",
                        m.environment_format_version,
                        metadata::ENVIRONMENT_FORMAT_VERSION
                    )));
                }
                Geometry::new(u64::from(m.page_size), m.file_length_boundary)?
            }
            None if !addresses.is_empty() => {
                return Err(Error::Unsupported(
                    "log files without startup-metadata: format of Xodus < 3.0, open it once \
                     with Xodus 3.1 to migrate"
                        .into(),
                ));
            }
            None => Geometry::new(u64::from(config.page_size), config.log_file_size)?,
        };

        let mut files = BTreeMap::new();
        let last = addresses.last().copied();
        for &addr in &addresses {
            if addr % geometry.file_size != 0 {
                return Err(Error::Corrupted(format!(
                    "log file {} is not aligned to the file size {}",
                    log_file_name(addr),
                    geometry.file_size
                )));
            }
            let is_last = Some(addr) == last;
            let file = LogFile::open(&dir.join(log_file_name(addr)), !is_last)?;
            let len = file.len.load(Ordering::Relaxed);
            if (!is_last && len != geometry.file_size) || len > geometry.file_size {
                return Err(Error::Corrupted(format!(
                    "log file {} has length {len}, expected {}",
                    log_file_name(addr),
                    geometry.file_size
                )));
            }
            files.insert(addr, Arc::new(file));
        }

        let pages = (config.log_cache_bytes / geometry.page_size).max(16) as usize;
        let reader = Self {
            dir: dir.to_path_buf(),
            geometry,
            files: ArcSwap::from_pointee(files),
            metadata,
            high_address: AtomicU64::new(0),
            tail: ArcSwap::from_pointee(None),
            cache: quick_cache::sync::Cache::new(pages),
        };
        reader.init_high_address()?;
        Ok(reader)
    }

    /// Computes the high address, validating a partially written last page.
    fn init_high_address(&self) -> Result<()> {
        let files = self.files.load();
        let Some((&addr, last)) = files.iter().next_back() else {
            return Ok(());
        };
        let len = last.len.load(Ordering::Relaxed);
        let tail = len % self.geometry.page_size;
        if tail == 0 {
            self.high_address.store(addr + len, Ordering::Release);
            return Ok(());
        }
        let page_addr = addr + len - tail;
        let mut buf = vec![0u8; tail as usize];
        last.read_exact_at(&mut buf, page_addr - addr)?;
        let valid = valid_partial_page_len(&buf, self.geometry.chunk());
        if valid < tail {
            log::warn!(
                "entitystore: last page {page_addr} of {} is partially written; {valid} of {tail} bytes \
                 are covered by a hash-code record, the rest is ignored",
                log_file_name(addr)
            );
        }
        self.high_address
            .store(page_addr + valid, Ordering::Release);
        if valid > 0 {
            buf.truncate(valid as usize);
            self.tail
                .store(Arc::new(Some((page_addr, Bytes::from(buf)))));
        }
        Ok(())
    }

    /// Directory of the environment.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Page and file size.
    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// Startup metadata, if present.
    pub fn metadata(&self) -> Option<&StartupMetadata> {
        self.metadata.as_ref()
    }

    /// End of the valid data (`Log.highReadAddress`).
    pub fn high_address(&self) -> u64 {
        self.high_address.load(Ordering::Acquire)
    }

    /// `(start address, length)` of every log file, ascending.
    pub fn files(&self) -> Vec<(u64, u64)> {
        self.files
            .load()
            .iter()
            .map(|(&a, f)| (a, f.len.load(Ordering::Relaxed)))
            .collect()
    }

    /// Address of the first record (start of the oldest file).
    pub fn low_address(&self) -> u64 {
        self.files.load().keys().next().copied().unwrap_or(0)
    }

    /// Valid record bytes of the partially written last page, if any.
    pub fn tail_page(&self) -> Option<(u64, Bytes)> {
        (**self.tail.load()).clone()
    }

    // --- publication by the writer -----------------------------------------

    /// Registers a newly created file, or re-registers a closed (now
    /// immutable) one so that it gets memory-mapped.
    pub(crate) fn publish_file(&self, address: u64, immutable: bool) -> Result<()> {
        let file = Arc::new(LogFile::open(
            &self.dir.join(log_file_name(address)),
            immutable,
        )?);
        self.files.rcu(|m| {
            let mut m = BTreeMap::clone(m);
            m.insert(address, file.clone());
            m
        });
        Ok(())
    }

    /// Records the on-disk length of the file being written.
    pub(crate) fn publish_file_len(&self, address: u64, len: u64) {
        if let Some(f) = self.files.load().get(&address) {
            f.len.store(len, Ordering::Release);
        }
    }

    /// Caches a completed page (record bytes only).
    pub(crate) fn publish_page(&self, page_address: u64, bytes: Bytes) {
        self.cache.insert(page_address, bytes);
    }

    /// Publishes the partially written last page and the new high address.
    pub(crate) fn publish_tail(&self, tail: Option<(u64, Bytes)>, high_address: u64) {
        self.tail.store(Arc::new(tail));
        self.high_address.store(high_address, Ordering::Release);
    }

    /// Forgets a file deleted by the GC and its cached pages.
    pub(crate) fn remove_file(&self, address: u64) {
        self.files.rcu(|m| {
            let mut m = BTreeMap::clone(m);
            m.remove(&address);
            m
        });
        let mut page = address;
        while page < address + self.geometry.file_size {
            self.cache.remove(&page);
            page += self.geometry.page_size;
        }
    }

    /// Forgets everything at or after `address` (recovery truncation):
    /// files starting at or after it and cached pages from its page on.
    pub(crate) fn forget_from(&self, address: u64) {
        let g = self.geometry;
        let old_high = self.high_address();
        self.files.rcu(|m| {
            let mut m = BTreeMap::clone(m);
            m.retain(|&a, _| a < address);
            m
        });
        let mut page = g.page_of(address);
        while page < old_high {
            self.cache.remove(&page);
            page += g.page_size;
        }
        self.tail.store(Arc::new(None));
        self.high_address.store(address, Ordering::Release);
    }

    /// Record bytes of the page at `page_address` (footer removed), after
    /// verifying its hash. Shorter than a chunk only for the partial last page.
    pub fn page(&self, page_address: u64) -> Result<Bytes> {
        debug_assert_eq!(page_address % self.geometry.page_size, 0);
        if let Some((addr, bytes)) = &**self.tail.load()
            && *addr == page_address
        {
            return Ok(bytes.clone());
        }
        if let Some(p) = self.cache.get(&page_address) {
            return Ok(p);
        }
        let high = self.high_address();
        if page_address >= high {
            return Err(Error::Corrupted(format!(
                "page {page_address} is beyond the end of the log ({high})"
            )));
        }
        let file_addr = self.geometry.file_of(page_address);
        let files = self.files.load();
        let file = files.get(&file_addr).ok_or_else(|| {
            Error::NotFound(format!(
                "log file {} for address {page_address}",
                log_file_name(file_addr)
            ))
        })?;
        let mut buf = vec![0u8; self.geometry.page_size as usize];
        file.read_exact_at(&mut buf, page_address - file_addr)?;
        let chunk = self.geometry.chunk() as usize;
        let stored = u64::from_be_bytes(buf[chunk..].try_into().unwrap());
        let computed = xxhash_rust::xxh64::xxh64(&buf[..chunk], HASH_SEED);
        if stored != computed {
            return Err(Error::Corrupted(format!(
                "page {page_address} in {} is broken: hash mismatch",
                log_file_name(file_addr)
            )));
        }
        buf.truncate(chunk);
        let page = Bytes::from(buf);
        self.cache.insert(page_address, page.clone());
        Ok(page)
    }

    /// Reads the record at `address` (Java: `Log.read`).
    pub fn read(&self, address: u64) -> Result<Loggable> {
        let g = self.geometry;
        let address = g.normalize(address);
        let high = self.high_address();
        if address >= high {
            return Err(Error::Corrupted(format!(
                "no record at {address}: end of log is {high}"
            )));
        }
        let mut cur = Cursor::new(self, address)?;
        let kind = cur.byte()? ^ 0x80;
        if kind == NULL_TYPE {
            return Ok(Loggable {
                address,
                kind,
                structure_id: 0,
                data: Bytes::new(),
                end: g.adjust(address, 1),
            });
        }
        if kind == HASH_CODE_TYPE {
            let data = cur.take(HASH_SIZE as usize)?;
            return Ok(Loggable {
                address,
                kind,
                structure_id: 0,
                data,
                end: address + HASH_CODE_LOGGABLE_LEN,
            });
        }
        if kind & 0x80 != 0 {
            return Err(Error::Corrupted(format!(
                "loggable at {address} has a negative type"
            )));
        }
        let structure_id = cur.varint()?;
        let data_len = cur.varint()?;
        if structure_id > i32::MAX as u64 {
            return Err(Error::Corrupted(format!(
                "loggable at {address}: structure id {structure_id} out of range"
            )));
        }
        if data_len > g.file_size.min(i32::MAX as u64) {
            return Err(Error::Corrupted(format!(
                "loggable at {address}: data length {data_len} out of range"
            )));
        }
        let data_address = cur.address();
        let in_page = data_len > 0 && cur.remaining_in_page() >= data_len;
        let data = cur.take(data_len as usize)?;
        // Same rule as Java: SinglePageLoggable vs MultiPageLoggable.
        let end = if in_page {
            data_address + data_len
        } else {
            g.adjust(data_address, data_len)
        };
        if g.file_of(address) != g.file_of(end - 1) {
            return Err(Error::Corrupted(format!(
                "loggable at {address} crosses a file boundary"
            )));
        }
        Ok(Loggable {
            address,
            kind,
            structure_id: structure_id as u32,
            data,
            end,
        })
    }

    /// Iterates over all records from `address` to the end of the log.
    pub fn iter_from(&self, address: u64) -> LoggableIter<'_> {
        LoggableIter {
            reader: self,
            next: self.geometry.normalize(address),
            failed: false,
        }
    }
}

/// Valid prefix of a partially written page: the end of the last hash-code
/// loggable whose hash matches the bytes before it (Java:
/// `BufferedDataWriter.findValidPagePart`, without its off-by-one that ignores
/// a hash-code loggable ending exactly at the end of the written bytes).
fn valid_partial_page_len(bytes: &[u8], chunk: u64) -> u64 {
    let n = HASH_CODE_LOGGABLE_LEN as usize;
    let limit = bytes.len().min(chunk as usize);
    let mut valid = 0;
    for i in 0..limit.saturating_sub(n - 1) {
        if bytes[i] != (HASH_CODE_TYPE ^ 0x80) {
            continue;
        }
        let stored = u64::from_be_bytes(bytes[i + 1..i + n].try_into().unwrap());
        if xxhash_rust::xxh64::xxh64(&bytes[..i], HASH_SEED) == stored {
            valid = (i + n) as u64;
        }
    }
    valid
}

/// Sequential reader over record bytes that skips page footers.
struct Cursor<'a> {
    reader: &'a LogReader,
    page_address: u64,
    page: Bytes,
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(reader: &'a LogReader, address: u64) -> Result<Self> {
        let page_address = reader.geometry.page_of(address);
        Ok(Self {
            reader,
            page_address,
            page: reader.page(page_address)?,
            offset: (address - page_address) as usize,
        })
    }

    /// Moves to the next page when the current one is exhausted.
    fn ensure_byte(&mut self) -> Result<()> {
        if self.offset >= self.page.len() {
            let g = self.reader.geometry;
            let next = self.page_address + g.page_size;
            if g.file_of(next) != g.file_of(self.page_address) {
                return Err(Error::Corrupted(
                    "record crosses a file boundary".to_owned(),
                ));
            }
            self.page = self.reader.page(next)?;
            self.page_address = next;
            self.offset = 0;
        }
        Ok(())
    }

    fn byte(&mut self) -> Result<u8> {
        self.ensure_byte()?;
        let b = self.page[self.offset];
        self.offset += 1;
        Ok(b)
    }

    fn varint(&mut self) -> Result<u64> {
        let mut buf = [0u8; 10];
        for i in 0..buf.len() {
            buf[i] = self.byte()?;
            if buf[i] & 0x80 != 0 {
                return Ok(read_varint(&buf[..=i])?.0);
            }
        }
        Err(Error::Corrupted("varint longer than 10 bytes".to_owned()))
    }

    /// Current address, past a footer if the page chunk is exhausted.
    fn address(&self) -> u64 {
        self.reader
            .geometry
            .normalize(self.page_address + self.offset as u64)
    }

    fn remaining_in_page(&self) -> u64 {
        self.page.len().saturating_sub(self.offset) as u64
    }

    fn take(&mut self, n: usize) -> Result<Bytes> {
        if n == 0 {
            return Ok(Bytes::new());
        }
        self.ensure_byte()?;
        if self.page.len() - self.offset >= n {
            let out = self.page.slice(self.offset..self.offset + n);
            self.offset += n;
            return Ok(out);
        }
        let mut out = BytesMut::with_capacity(n);
        while out.len() < n {
            self.ensure_byte()?;
            let k = (n - out.len()).min(self.page.len() - self.offset);
            out.extend_from_slice(&self.page[self.offset..self.offset + k]);
            self.offset += k;
        }
        Ok(out.freeze())
    }
}

/// Iterator returned by [`LogReader::iter_from`]. Stops after the first error.
pub(crate) struct LoggableIter<'a> {
    reader: &'a LogReader,
    next: u64,
    failed: bool,
}

impl Iterator for LoggableIter<'_> {
    type Item = Result<Loggable>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.next >= self.reader.high_address() {
            return None;
        }
        // Skip gaps left by deleted (GC'ed) files.
        let g = self.reader.geometry;
        let files = self.reader.files.load();
        if !files.contains_key(&g.file_of(self.next)) {
            match files.range(self.next..).next() {
                Some((&a, _)) => self.next = a,
                None => return None,
            }
        }
        match self.reader.read(self.next) {
            Ok(l) => {
                self.next = g.normalize(l.end);
                Some(Ok(l))
            }
            Err(e) => {
                self.failed = true;
                Some(Err(e))
            }
        }
    }
}
