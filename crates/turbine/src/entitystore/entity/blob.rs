//! Blobs: handles, the file system vault (Java: `FileSystemBlobVault`,
//! version 1) and blob strings (`UTFUtil.writeUTF`).

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::entitystore::error::{Error, Result};

/// Handle of an empty blob (`EMPTY_BLOB_HANDLE`).
pub(crate) const EMPTY_HANDLE: u64 = i64::MAX as u64;
/// Handle of a blob stored inline after the handle (`IN_PLACE_BLOB_HANDLE`).
pub(crate) const IN_PLACE_HANDLE: u64 = EMPTY_HANDLE - 1;
/// Inline blob deduplicated by hash (`IN_PLACE_BLOB_REFERENCE_HANDLE`, only
/// written in the bitmap format, which is out of scope).
pub(crate) const IN_PLACE_REFERENCE_HANDLE: u64 = EMPTY_HANDLE - 2;

/// Directory of the vault inside the environment (`BLOBS_DIR`).
pub(crate) const BLOBS_DIR: &str = "blobs";
const VERSION_FILE: &str = "version";
const TMP_DIR: &str = "blob-tmp-dir";
const EXTENSION: &str = ".blob";
const VAULT_VERSION: i32 = 1;

/// The file system blob vault.
#[derive(Debug)]
pub(crate) struct BlobVault {
    dir: PathBuf,
    tmp_counter: AtomicU64,
}

impl BlobVault {
    /// Opens (and, unless read-only, creates) the vault in `env_dir/blobs`.
    pub(crate) fn open(env_dir: &Path, read_only: bool) -> Result<Self> {
        let dir = env_dir.join(BLOBS_DIR);
        let version_file = dir.join(VERSION_FILE);
        if version_file.exists() {
            let bytes = std::fs::read(&version_file)?;
            let version = bytes
                .get(..4)
                .map(|b| i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
                .ok_or_else(|| Error::Corrupted(format!("{}", version_file.display())))?;
            if version != VAULT_VERSION {
                return Err(Error::Unsupported(format!(
                    "blob vault version {version} (only version {VAULT_VERSION} is supported)"
                )));
            }
        } else if dir.exists() && std::fs::read_dir(&dir)?.next().is_some() {
            return Err(Error::Unsupported(
                "blob vault without a version file (pre-2017 layout)".into(),
            ));
        } else if !read_only {
            std::fs::create_dir_all(&dir)?;
            std::fs::write(&version_file, VAULT_VERSION.to_be_bytes())?;
        }
        if !read_only {
            let tmp = dir.join(TMP_DIR);
            if tmp.exists() {
                std::fs::remove_dir_all(&tmp)?;
            }
            std::fs::create_dir_all(&tmp)?;
        }
        Ok(Self {
            dir,
            tmp_counter: AtomicU64::new(0),
        })
    }

    /// Location of a blob file (`FileSystemBlobVault.getBlobLocation`): the
    /// handle's bytes from the most significant one, in lowercase hex without
    /// leading zeros, all but the last one as directories. `0x1A0B` →
    /// `blobs/1a/b.blob`, handles below 256 → `blobs/<hex>.blob`.
    pub(crate) fn path(&self, handle: u64) -> PathBuf {
        blob_path(&self.dir, handle)
    }

    /// A new temporary file name (`copyToTemporaryStore`).
    pub(crate) fn tmp_path(&self) -> PathBuf {
        let n = self.tmp_counter.fetch_add(1, Ordering::Relaxed);
        self.dir.join(TMP_DIR).join(format!("tmp-blob-{n}"))
    }

    /// Moves a committed temporary file to its final place.
    pub(crate) fn install(&self, handle: u64, tmp: &Path) -> Result<()> {
        let target = self.path(handle);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if target.exists() {
            return Err(Error::Corrupted(format!(
                "can't update existing blob file {}",
                target.display()
            )));
        }
        std::fs::rename(tmp, &target)?;
        Ok(())
    }

    /// Deletes a blob file whose handle is no longer referenced.
    pub(crate) fn delete(&self, handle: u64) {
        let path = self.path(handle);
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != io::ErrorKind::NotFound
        {
            log::warn!("entitystore: cannot delete blob {}: {e}", path.display());
        }
    }
}

pub(crate) fn blob_path(dir: &Path, mut handle: u64) -> PathBuf {
    let mut bytes = Vec::with_capacity(8);
    loop {
        bytes.push((handle & 0xff) as u8);
        handle >>= 8;
        if handle == 0 {
            break;
        }
    }
    let mut path = dir.to_path_buf();
    let last = bytes.remove(0);
    for b in bytes.iter().rev() {
        path.push(format!("{b:x}"));
    }
    path.push(format!("{last:x}{EXTENSION}"));
    path
}

/// Reader over a blob's content (`impl Read`).
#[derive(Debug)]
pub struct Blob {
    inner: BlobInner,
    len: u64,
}

#[derive(Debug)]
enum BlobInner {
    Memory(io::Cursor<Vec<u8>>),
    File(std::fs::File),
}

impl Blob {
    pub(crate) fn memory(bytes: Vec<u8>) -> Self {
        Self {
            len: bytes.len() as u64,
            inner: BlobInner::Memory(io::Cursor::new(bytes)),
        }
    }

    pub(crate) fn file(path: &Path, len: u64) -> Result<Self> {
        let file = std::fs::File::open(path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                Error::NotFound(format!("blob file {}", path.display()))
            } else {
                Error::Io(e)
            }
        })?;
        Ok(Self {
            inner: BlobInner::File(file),
            len,
        })
    }

    /// Size of the blob in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// `true` for an empty blob.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reads the whole blob.
    pub fn into_bytes(mut self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(usize::try_from(self.len).unwrap_or(0));
        self.read_to_end(&mut out)?;
        Ok(out)
    }
}

impl Read for Blob {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.inner {
            BlobInner::Memory(c) => c.read(buf),
            BlobInner::File(f) => f.read(buf),
        }
    }
}

/// UTF-16 units per `writeUTF` chunk (`UTFUtil.SINGLE_UTF_CHUNK_SIZE`).
const UTF_CHUNK: usize = 0x10000 / 3;

/// `UTFUtil.writeUTF`: the string in chunks of 21845 UTF-16 units, each
/// written by `DataOutputStream.writeUTF` (2-byte length, modified UTF-8 per
/// UTF-16 unit, so a surrogate pair may span two chunks).
pub(crate) fn encode_blob_string(s: &str) -> Vec<u8> {
    let units: Vec<u16> = s.encode_utf16().collect();
    let mut out = Vec::with_capacity(units.len() + 2);
    for chunk in units.chunks(UTF_CHUNK) {
        let start = out.len();
        out.extend_from_slice(&[0, 0]);
        for &u in chunk {
            match u {
                0x0001..=0x007f => out.push(u as u8),
                0x0000 | 0x0080..=0x07ff => {
                    out.push(0xc0 | (u >> 6) as u8);
                    out.push(0x80 | (u & 0x3f) as u8);
                }
                _ => {
                    out.push(0xe0 | (u >> 12) as u8);
                    out.push(0x80 | ((u >> 6) & 0x3f) as u8);
                    out.push(0x80 | (u & 0x3f) as u8);
                }
            }
        }
        let len = (out.len() - start - 2) as u16;
        out[start..start + 2].copy_from_slice(&len.to_be_bytes());
    }
    out
}

/// Reverse of [`encode_blob_string`] (`UTFUtil.readUTF`).
pub(crate) fn decode_blob_string(bytes: &[u8]) -> Result<String> {
    let bad = || Error::Corrupted("malformed blob string".into());
    let mut units = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        let len = rest.get(..2).ok_or_else(bad)?;
        let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
        let mut chunk = rest.get(2..2 + len).ok_or_else(bad)?;
        rest = &rest[2 + len..];
        while let Some((&b, tail)) = chunk.split_first() {
            let (u, n) = match b {
                0x00..=0x7f => (u16::from(b), 1),
                0xc0..=0xdf => {
                    let b2 = *tail.first().ok_or_else(bad)?;
                    ((u16::from(b & 0x1f) << 6) | u16::from(b2 & 0x3f), 2)
                }
                0xe0..=0xef => {
                    let t = tail.get(..2).ok_or_else(bad)?;
                    (
                        (u16::from(b & 0x0f) << 12)
                            | (u16::from(t[0] & 0x3f) << 6)
                            | u16::from(t[1] & 0x3f),
                        3,
                    )
                }
                _ => return Err(bad()),
            };
            units.push(u);
            chunk = &chunk[n..];
        }
    }
    String::from_utf16(&units).map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_follow_java() {
        let d = Path::new("v");
        assert_eq!(blob_path(d, 0), Path::new("v/0.blob"));
        assert_eq!(blob_path(d, 0xff), Path::new("v/ff.blob"));
        assert_eq!(blob_path(d, 0x1a0b), Path::new("v/1a/b.blob"));
        assert_eq!(blob_path(d, 0x0100), Path::new("v/1/0.blob"));
        assert_eq!(blob_path(d, 0x01_0203), Path::new("v/1/2/3.blob"));
    }

    #[test]
    fn blob_strings_roundtrip() {
        for s in ["", "abc", "Plan \u{1F681} ąę\0"] {
            assert_eq!(decode_blob_string(&encode_blob_string(s)).unwrap(), s);
        }
        // Java: writeUTF("Plan 🚁 ąę") = 00 10 "Plan " ed a0 bd ed ba 81 20 c4 85 c4 99
        assert_eq!(encode_blob_string("Plan \u{1F681} ąę").len(), 18);
        // A surrogate pair split between two chunks.
        let mut long = "a".repeat(UTF_CHUNK - 1);
        long.push('\u{1F681}');
        long.push('z');
        let enc = encode_blob_string(&long);
        assert_eq!(decode_blob_string(&enc).unwrap(), long);
    }
}
