//! `startup-metadata-0` / `startup-metadata-1` (Java: `StartupMetadata`).
//!
//! 45 bytes, big-endian:
//!
//! | offset | size | field |
//! |---|---|---|
//! | 0 | 8 | xxHash64 (seed `0xADEF1279A`) of bytes `8..45` |
//! | 8 | 8 | file version |
//! | 16 | 4 | metadata format version (`1`) |
//! | 20 | 4 | environment format version (`2`) |
//! | 24 | 8 | `DatabaseRoot` address (`-1` while the environment is open) |
//! | 32 | 4 | page size |
//! | 36 | 8 | file length boundary (size of one `.xd` file) |
//! | 44 | 1 | correctly-closed flag |
//!
//! Only one of the two files exists in steady state: on open Java writes a
//! stub (root `-1`, not closed, version + 1) to the *other* file and deletes
//! the old one; on close it switches files again and stores the real root.

use super::HASH_SEED;
use crate::xodus::error::{Error, Result};
use std::path::Path;

/// File name of the "zero" metadata file.
pub(crate) const ZERO_FILE_NAME: &str = "startup-metadata-0";
/// File name of the "first" metadata file.
pub(crate) const FIRST_FILE_NAME: &str = "startup-metadata-1";
/// Serialized size in bytes.
pub(crate) const FILE_SIZE: usize = 45;
/// Supported metadata format version.
pub(crate) const FORMAT_VERSION: u32 = 1;
/// Supported environment format version (`EnvironmentImpl.CURRENT_FORMAT_VERSION`).
pub(crate) const ENVIRONMENT_FORMAT_VERSION: u32 = 2;

/// Decoded startup metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartupMetadata {
    /// Monotonic version; the valid file with the higher version wins.
    pub version: u64,
    /// Environment format version (must be [`ENVIRONMENT_FORMAT_VERSION`]).
    pub environment_format_version: u32,
    /// Address of the last `DatabaseRoot`, `-1` if unknown (not closed).
    pub root_address: i64,
    /// Log page size in bytes.
    pub page_size: u32,
    /// Size of one `.xd` file in bytes.
    pub file_length_boundary: u64,
    /// The environment was closed correctly (no recovery scan needed).
    pub correctly_closed: bool,
    /// `true` if read from [`ZERO_FILE_NAME`].
    pub from_zero_file: bool,
}

impl StartupMetadata {
    /// Parses one metadata file. Returns `Ok(None)` when the content is not a
    /// valid metadata record (wrong size or hash), like Java's
    /// `getFileVersion` returning `-1`.
    pub(crate) fn parse(content: &[u8], from_zero_file: bool) -> Result<Option<Self>> {
        if content.len() != FILE_SIZE {
            return Ok(None);
        }
        let u32_at = |o: usize| u32::from_be_bytes(content[o..o + 4].try_into().unwrap());
        let u64_at = |o: usize| u64::from_be_bytes(content[o..o + 8].try_into().unwrap());
        if xxhash_rust::xxh64::xxh64(&content[8..], HASH_SEED) != u64_at(0) {
            return Ok(None);
        }
        let format = u32_at(16);
        if format != FORMAT_VERSION {
            return Err(Error::Corrupted(format!(
                "invalid startup metadata format {format}, expected {FORMAT_VERSION}"
            )));
        }
        Ok(Some(Self {
            version: u64_at(8),
            environment_format_version: u32_at(20),
            root_address: u64_at(24) as i64,
            page_size: u32_at(32),
            file_length_boundary: u64_at(36),
            correctly_closed: content[44] > 0,
            from_zero_file,
        }))
    }

    /// Serializes like `StartupMetadata.serialize`.
    #[allow(dead_code)] // used by the writer (M5)
    pub(crate) fn serialize(&self) -> [u8; FILE_SIZE] {
        let mut b = [0u8; FILE_SIZE];
        b[8..16].copy_from_slice(&self.version.to_be_bytes());
        b[16..20].copy_from_slice(&FORMAT_VERSION.to_be_bytes());
        b[20..24].copy_from_slice(&self.environment_format_version.to_be_bytes());
        b[24..32].copy_from_slice(&self.root_address.to_be_bytes());
        b[32..36].copy_from_slice(&self.page_size.to_be_bytes());
        b[36..44].copy_from_slice(&self.file_length_boundary.to_be_bytes());
        b[44] = u8::from(self.correctly_closed);
        let hash = xxhash_rust::xxh64::xxh64(&b[8..], HASH_SEED);
        b[0..8].copy_from_slice(&hash.to_be_bytes());
        b
    }

    /// Reads both metadata files from `dir` and returns the valid one with
    /// the higher version (Java: `StartupMetadata.open`, without its side
    /// effects). `None` if neither is valid.
    pub(crate) fn read(dir: &Path) -> Result<Option<Self>> {
        let load = |name: &str, zero: bool| -> Result<Option<Self>> {
            match std::fs::read(dir.join(name)) {
                Ok(content) => Self::parse(&content, zero),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            }
        };
        let zero = load(ZERO_FILE_NAME, true)?;
        let first = load(FIRST_FILE_NAME, false)?;
        Ok(match (zero, first) {
            (Some(z), Some(f)) => Some(if f.version > z.version { f } else { z }),
            (z, f) => z.or(f),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialize_roundtrip_and_hash() {
        let m = StartupMetadata {
            version: 7,
            environment_format_version: 2,
            root_address: 0x3d,
            page_size: 65536,
            file_length_boundary: 8 << 20,
            correctly_closed: true,
            from_zero_file: false,
        };
        let bytes = m.serialize();
        assert_eq!(StartupMetadata::parse(&bytes, false).unwrap(), Some(m));
        let mut broken = bytes;
        broken[30] ^= 1;
        assert_eq!(StartupMetadata::parse(&broken, false).unwrap(), None);
        assert_eq!(StartupMetadata::parse(&bytes[..44], false).unwrap(), None);
    }
}
