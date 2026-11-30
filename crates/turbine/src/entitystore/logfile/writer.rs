//! Append side of the log (Java: `BufferedDataWriter` and `Log.write*`).
//!
//! The writer keeps the current page in memory. Completed pages get their
//! xxHash64 footer and are written in place; the bytes of the incomplete page
//! are appended on [`flush`](LogWriter::flush) without a footer, and
//! [`sync`](LogWriter::sync) makes them verifiable with a hash-code record
//! (`0xFF` + xxHash64 of the page prefix) before `fsync`, exactly like Java.

use super::{Geometry, HASH_CODE_TYPE, HASH_SEED, HASH_SIZE, LogReader, NULL_TYPE, log_file_name};
use crate::entitystore::codec::write_varint;
use crate::entitystore::config::EnvConfig;
use crate::entitystore::error::{Error, Result};
use bytes::Bytes;
use std::fs::{File, OpenOptions};
use std::time::{Duration, Instant};

/// Padding byte (a null loggable).
const NULL_BYTE: u8 = NULL_TYPE ^ 0x80;
/// A sync with this many bytes or fewer left in the page pads it instead of
/// writing a hash-code record (footer + hash record + 1).
const MIN_SPACE_FOR_HASH_RECORD: usize = 2 * HASH_SIZE as usize + 1;

/// Appends records to the log. Owned by the single writer of an environment.
pub(crate) struct LogWriter {
    g: Geometry,
    /// Current page; only `written` bytes are meaningful.
    page: Vec<u8>,
    page_addr: u64,
    /// Record bytes in the current page (always `< chunk`).
    written: usize,
    /// Bytes of the current page already written to the file.
    committed: usize,
    /// Writable handle of the current file, if one is open.
    file: Option<File>,
    file_addr: u64,
    durable: bool,
    sync_period: Duration,
    last_sync: Instant,
    full_file_readonly: bool,
    /// Null padding written for records (address, address space used);
    /// the GC counts it as free space like Java does.
    pub(crate) padding: Vec<(u64, u64)>,
}

impl std::fmt::Debug for LogWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogWriter")
            .field("high", &self.high())
            .field("committed", &self.committed)
            .finish_non_exhaustive()
    }
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

impl LogWriter {
    /// Continues the log at its current high address. A partially written
    /// last page is taken over from the reader's tail page.
    pub fn open(log: &LogReader, config: &EnvConfig) -> Result<Self> {
        let g = log.geometry();
        let high = log.high_address();
        let page_addr = g.page_of(high);
        let written = (high - page_addr) as usize;
        let mut page = vec![0u8; g.page_size as usize];
        if written > 0 {
            let (_, bytes) = log
                .tail_page()
                .filter(|(a, b)| *a == page_addr && b.len() == written)
                .ok_or_else(|| {
                    Error::Corrupted("tail page does not match the high address".into())
                })?;
            page[..written].copy_from_slice(&bytes);
        }
        let file_addr = g.file_of(page_addr);
        let path = log.dir().join(log_file_name(file_addr));
        let file = if !high.is_multiple_of(g.file_size) || written > 0 {
            Some(OpenOptions::new().write(true).open(path)?)
        } else {
            None
        };
        Ok(Self {
            g,
            page,
            page_addr,
            written,
            committed: written,
            file,
            file_addr,
            durable: config.durable_write,
            sync_period: Duration::from_millis(config.sync_period_ms),
            last_sync: Instant::now(),
            full_file_readonly: config.full_file_readonly,
            padding: Vec::new(),
        })
    }

    fn chunk(&self) -> usize {
        self.g.chunk() as usize
    }

    /// Address the next record would get (Java: `writtenHighAddress`).
    pub fn high(&self) -> u64 {
        self.page_addr + self.written as u64
    }

    /// `true` if `address` lies in the file currently being written
    /// (Java: `Log.isLastWrittenFileAddress`).
    pub fn is_last_file_address(&self, address: u64) -> bool {
        self.g.file_of(address) == self.g.file_of(self.high())
    }

    fn ensure_file(&mut self, log: &LogReader) -> Result<()> {
        if self.file.is_some() {
            return Ok(());
        }
        self.file_addr = self.g.file_of(self.page_addr);
        let path = log.dir().join(log_file_name(self.file_addr));
        let existed = path.exists();
        // Keep existing bytes: the file may hold the start of this page.
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)?;
        if !existed {
            // Make the new directory entry durable (Java: syncDirectory).
            #[cfg(unix)]
            File::open(log.dir())?.sync_all()?;
        }
        self.file = Some(file);
        log.publish_file(self.file_addr, false)?;
        Ok(())
    }

    fn file_offset(&self, page_offset: usize) -> u64 {
        self.page_addr - self.file_addr + page_offset as u64
    }

    /// Completes the current page: footer, write, cache, advance.
    fn finish_page(&mut self, log: &LogReader) -> Result<()> {
        let chunk = self.chunk();
        debug_assert_eq!(self.written, chunk);
        let hash = xxhash_rust::xxh64::xxh64(&self.page[..chunk], HASH_SEED);
        self.page[chunk..].copy_from_slice(&hash.to_be_bytes());
        let file = self.file.as_ref().expect("file open while writing");
        write_all_at(
            file,
            &self.page[self.committed..],
            self.file_offset(self.committed),
        )?;
        log.publish_page(self.page_addr, Bytes::copy_from_slice(&self.page[..chunk]));
        log.publish_file_len(self.file_addr, self.file_offset(self.page.len()));
        self.page_addr += self.g.page_size;
        self.written = 0;
        self.committed = 0;
        self.page.fill(0);
        if self.page_addr.is_multiple_of(self.g.file_size) {
            self.close_file(log)?;
        }
        Ok(())
    }

    /// Closes a full file: fsync, read-only permissions, re-map for readers.
    fn close_file(&mut self, log: &LogReader) -> Result<()> {
        if let Some(file) = self.file.take() {
            file.sync_all()?;
            if self.full_file_readonly {
                let path = log.dir().join(log_file_name(self.file_addr));
                let mut perms = std::fs::metadata(&path)?.permissions();
                perms.set_readonly(true);
                std::fs::set_permissions(&path, perms)?;
            }
            log.publish_file(self.file_addr, true)?;
        }
        Ok(())
    }

    fn put_bytes(&mut self, log: &LogReader, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let n = (self.chunk() - self.written).min(data.len());
            self.page[self.written..self.written + n].copy_from_slice(&data[..n]);
            self.written += n;
            data = &data[n..];
            if self.written == self.chunk() {
                self.finish_page(log)?;
                if !data.is_empty() {
                    self.ensure_file(log)?;
                }
            }
        }
        Ok(())
    }

    /// Pads the current page with nulls up to its footer (Java:
    /// `padPageWithNulls`). Returns the address space consumed.
    pub fn pad_page(&mut self, log: &LogReader) -> Result<u64> {
        if self.written == 0 {
            return Ok(0);
        }
        let start = self.high();
        let chunk = self.chunk();
        self.page[self.written..chunk].fill(NULL_BYTE);
        self.written = chunk;
        self.finish_page(log)?;
        Ok(self.page_addr - start)
    }

    fn pad_file_tracked(&mut self, log: &LogReader) -> Result<()> {
        let start = self.high();
        self.pad_file(log)?;
        if self.high() > start {
            self.padding.push((start, self.high() - start));
        }
        Ok(())
    }

    /// Pads the rest of the current file with nulls (Java: `padWithNulls`).
    pub fn pad_file(&mut self, log: &LogReader) -> Result<()> {
        if self.written == 0 && self.page_addr.is_multiple_of(self.g.file_size) {
            return Ok(());
        }
        self.ensure_file(log)?;
        self.pad_page(log)?;
        while !self.page_addr.is_multiple_of(self.g.file_size) {
            let chunk = self.chunk();
            self.page[..chunk].fill(NULL_BYTE);
            self.written = chunk;
            self.finish_page(log)?;
        }
        Ok(())
    }

    /// Writes a record only if it fits into the current file
    /// (Java: `writeContinuously`). `Ok(None)` if it does not fit.
    pub fn write_continuously(
        &mut self,
        log: &LogReader,
        kind: u8,
        structure_id: u32,
        data: &[u8],
    ) -> Result<Option<u64>> {
        self.ensure_file(log)?;
        let mut header = Vec::with_capacity(11);
        header.push(kind ^ 0x80);
        write_varint(&mut header, u64::from(structure_id));
        write_varint(&mut header, data.len() as u64);
        let record_len = header.len() + data.len();
        let left = self.chunk() - self.written;
        // Short records do not start at the end of a page.
        let delta =
            if left > 0 && left < record_len && record_len < (self.g.page_size as usize >> 4) {
                left + HASH_SIZE as usize
            } else {
                0
            };
        let high = self.high();
        let remainder = self.g.file_size - high % self.g.file_size;
        if self.g.adjust(high, (record_len + delta) as u64) - high > remainder {
            return Ok(None);
        }
        if delta > 0 {
            let start = self.high();
            let used = self.pad_page(log)?;
            self.padding.push((start, used));
            self.ensure_file(log)?;
        }
        let address = self.high();
        self.put_bytes(log, &header)?;
        self.put_bytes(log, data)?;
        Ok(Some(address))
    }

    /// Writes a record, starting a new file if it does not fit into the
    /// current one (Java: `Log.write`).
    pub fn write(
        &mut self,
        log: &LogReader,
        kind: u8,
        structure_id: u32,
        data: &[u8],
    ) -> Result<u64> {
        if let Some(a) = self.write_continuously(log, kind, structure_id, data)? {
            return Ok(a);
        }
        self.pad_file_tracked(log)?;
        self.write_continuously(log, kind, structure_id, data)?
            .ok_or_else(|| {
                Error::InvalidArgument(format!(
                    "record of {} bytes exceeds the log file size",
                    data.len()
                ))
            })
    }

    /// Writes a record only if it fits into the current file; otherwise pads
    /// the file and returns `None` (Java: `Log.tryWrite`).
    pub fn try_write(
        &mut self,
        log: &LogReader,
        kind: u8,
        structure_id: u32,
        data: &[u8],
    ) -> Result<Option<u64>> {
        let r = self.write_continuously(log, kind, structure_id, data)?;
        if r.is_none() {
            self.pad_file_tracked(log)?;
        }
        Ok(r)
    }

    /// Writes the incomplete page's new bytes to the file and publishes them
    /// to readers.
    pub fn flush(&mut self, log: &LogReader) -> Result<()> {
        if self.written > self.committed {
            let file = self.file.as_ref().expect("file open while writing");
            write_all_at(
                file,
                &self.page[self.committed..self.written],
                self.file_offset(self.committed),
            )?;
            self.committed = self.written;
            log.publish_file_len(self.file_addr, self.file_offset(self.written));
        }
        let tail = (self.written > 0).then(|| {
            (
                self.page_addr,
                Bytes::copy_from_slice(&self.page[..self.written]),
            )
        });
        log.publish_tail(tail, self.high());
        Ok(())
    }

    /// Makes everything written so far durable (Java: `doSync`).
    pub fn sync(&mut self, log: &LogReader) -> Result<()> {
        if self.written > 0 {
            if self.page.len() - self.written <= MIN_SPACE_FOR_HASH_RECORD {
                self.pad_page(log)?;
            } else {
                let hash = xxhash_rust::xxh64::xxh64(&self.page[..self.written], HASH_SEED);
                let w = self.written;
                self.page[w] = HASH_CODE_TYPE ^ 0x80;
                self.page[w + 1..w + 9].copy_from_slice(&hash.to_be_bytes());
                self.written += 1 + HASH_SIZE as usize;
            }
        }
        self.flush(log)?;
        if let Some(f) = &self.file {
            f.sync_data()?;
        }
        self.last_sync = Instant::now();
        Ok(())
    }

    /// End of a commit: flush, and sync if the policy says so
    /// (`durable_write`, or `sync_period` elapsed — Java's `endWrite`).
    pub fn end_commit(&mut self, log: &LogReader) -> Result<()> {
        self.flush(log)?;
        if self.durable || self.last_sync.elapsed() >= self.sync_period {
            self.sync(log)?;
        }
        Ok(())
    }

    /// Pads the last page and syncs (environment close).
    pub fn close(&mut self, log: &LogReader) -> Result<()> {
        self.pad_page(log)?;
        self.flush(log)?;
        if let Some(f) = &self.file {
            f.sync_all()?;
        }
        Ok(())
    }
}
