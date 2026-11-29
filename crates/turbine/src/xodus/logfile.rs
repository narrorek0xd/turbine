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
// Parts of the reader are only used by the environment from M4 on.
#![allow(dead_code)]

mod metadata;
mod mmap;
#[cfg(test)]
mod tests;

pub(crate) use metadata::StartupMetadata;

use super::codec::read_varint;
use super::config::EnvConfig;
use super::error::{Error, Result};
use bytes::{Bytes, BytesMut};
use memmap2::Mmap;
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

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

    /// Hash-code record.
    pub fn is_hash_code(&self) -> bool {
        self.kind == HASH_CODE_TYPE
    }
}

/// An open `.xd` file.
#[derive(Debug)]
struct LogFile {
    file: File,
    len: u64,
    /// Present for immutable (non-last) files.
    map: Option<Mmap>,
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
pub(crate) struct LogReader {
    dir: PathBuf,
    geometry: Geometry,
    files: BTreeMap<u64, LogFile>,
    metadata: Option<StartupMetadata>,
    /// End of the verified data: last file's start + its valid length.
    high_address: u64,
    /// Verified page contents (footer stripped), keyed by page address.
    cache: quick_cache::sync::Cache<u64, Bytes>,
}

impl std::fmt::Debug for LogReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogReader")
            .field("dir", &self.dir)
            .field("geometry", &self.geometry)
            .field("files", &self.files.keys().collect::<Vec<_>>())
            .field("high_address", &self.high_address)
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
            let file = File::open(dir.join(log_file_name(addr)))?;
            let len = file.metadata()?.len();
            let is_last = Some(addr) == last;
            if (!is_last && len != geometry.file_size) || len > geometry.file_size {
                return Err(Error::Corrupted(format!(
                    "log file {} has length {len}, expected {}",
                    log_file_name(addr),
                    geometry.file_size
                )));
            }
            let map = if !is_last && len > 0 {
                Some(mmap::map_immutable(&file)?)
            } else {
                None
            };
            files.insert(addr, LogFile { file, len, map });
        }

        let pages = (config.log_cache_bytes / geometry.page_size).max(16) as usize;
        let mut reader = Self {
            dir: dir.to_path_buf(),
            geometry,
            files,
            metadata,
            high_address: 0,
            cache: quick_cache::sync::Cache::new(pages),
        };
        reader.init_high_address()?;
        Ok(reader)
    }

    /// Computes the high address, validating a partially written last page.
    fn init_high_address(&mut self) -> Result<()> {
        let Some((&addr, last)) = self.files.iter().next_back() else {
            return Ok(());
        };
        let tail = last.len % self.geometry.page_size;
        if tail == 0 {
            self.high_address = addr + last.len;
            return Ok(());
        }
        let page_addr = addr + last.len - tail;
        let mut buf = vec![0u8; tail as usize];
        last.read_exact_at(&mut buf, page_addr - addr)?;
        let valid = valid_partial_page_len(&buf, self.geometry.chunk());
        if valid < tail {
            log::warn!(
                "xodus: last page {page_addr} of {} is partially written; {valid} of {tail} bytes \
                 are covered by a hash-code record, the rest is ignored",
                log_file_name(addr)
            );
        }
        self.high_address = page_addr + valid;
        if valid > 0 {
            buf.truncate(valid as usize);
            self.cache.insert(page_addr, Bytes::from(buf));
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
        self.high_address
    }

    /// `(start address, length)` of every log file, ascending.
    pub fn files(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.files.iter().map(|(&a, f)| (a, f.len))
    }

    /// Address of the first record (start of the oldest file).
    pub fn low_address(&self) -> u64 {
        self.files.keys().next().copied().unwrap_or(0)
    }

    /// Record bytes of the page at `page_address` (footer removed), after
    /// verifying its hash. Shorter than a chunk only for the partial last page.
    pub fn page(&self, page_address: u64) -> Result<Bytes> {
        debug_assert_eq!(page_address % self.geometry.page_size, 0);
        if let Some(p) = self.cache.get(&page_address) {
            return Ok(p);
        }
        if page_address >= self.high_address {
            return Err(Error::Corrupted(format!(
                "page {page_address} is beyond the end of the log ({})",
                self.high_address
            )));
        }
        let file_addr = self.geometry.file_of(page_address);
        let file = self.files.get(&file_addr).ok_or_else(|| {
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
        if address >= self.high_address {
            return Err(Error::Corrupted(format!(
                "no record at {address}: end of log is {}",
                self.high_address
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
        if self.failed || self.next >= self.reader.high_address {
            return None;
        }
        // Skip gaps left by deleted (GC'ed) files.
        let g = self.reader.geometry;
        if !self.reader.files.contains_key(&g.file_of(self.next)) {
            match self.reader.files.range(self.next..).next() {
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
