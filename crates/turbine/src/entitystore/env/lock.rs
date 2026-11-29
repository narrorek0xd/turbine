//! The `xd.lck` environment lock (Java: `LockingManager`).
//!
//! Java locks the file with `FileChannel.tryLock()`, which on Linux and macOS
//! is an exclusive POSIX record lock (`fcntl(F_SETLK, F_WRLCK)`) over the
//! whole file. Using the same kind of lock makes Java and Rust processes
//! exclude each other. POSIX locks belong to the process, so a second open
//! within the same process would not conflict; an in-process registry
//! covers that case.

use crate::entitystore::error::{Error, Result};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Name of the lock file.
pub(crate) const LOCK_FILE_NAME: &str = "xd.lck";

fn registry() -> &'static Mutex<HashSet<PathBuf>> {
    static LOCKED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    LOCKED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Held for the lifetime of a writable environment.
#[derive(Debug)]
pub(crate) struct EnvLock {
    /// Keeps the POSIX lock: closing this descriptor releases it.
    _file: File,
    key: PathBuf,
}

impl EnvLock {
    /// Locks `dir`, failing with [`Error::Locked`] if another process or
    /// another environment of this process holds the lock.
    pub fn acquire(dir: &Path) -> Result<Self> {
        let key = dir.canonicalize()?;
        if !registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone())
        {
            return Err(Error::Locked(format!(
                "{} is already open in this process",
                dir.display()
            )));
        }
        match Self::lock_file(dir) {
            Ok(file) => Ok(Self { _file: file, key }),
            Err(e) => {
                registry()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key);
                Err(e)
            }
        }
    }

    fn lock_file(dir: &Path) -> Result<File> {
        let path = dir.join(LOCK_FILE_NAME);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        if !try_lock(&file)? {
            let mut owner = String::new();
            let _ = file.read_to_string(&mut owner);
            return Err(Error::Locked(format!(
                "{}: {}",
                path.display(),
                owner.lines().next().unwrap_or("unknown owner")
            )));
        }
        // Informative content, in the format Java writes.
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        write!(
            file,
            "Private property of Exodus: {}@localhost\n\nturbine::entitystore (Rust)\n",
            std::process::id()
        )?;
        file.sync_data()?;
        Ok(file)
    }
}

impl Drop for EnvLock {
    fn drop(&mut self) {
        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// Exclusive non-blocking POSIX lock over the whole file. `Ok(false)` if
/// another process holds it.
#[cfg(unix)]
fn try_lock(file: &File) -> Result<bool> {
    use nix::errno::Errno;
    use nix::fcntl::{FcntlArg, fcntl};
    use nix::libc;
    let lock = libc::flock {
        l_type: libc::F_WRLCK as libc::c_short,
        l_whence: libc::SEEK_SET as libc::c_short,
        l_start: 0,
        l_len: 0, // to the end of the file, however long it gets
        l_pid: 0,
    };
    match fcntl(file, FcntlArg::F_SETLK(&lock)) {
        Ok(_) => Ok(true),
        Err(Errno::EACCES | Errno::EAGAIN) => Ok(false),
        Err(e) => Err(std::io::Error::from(e).into()),
    }
}

/// Non-unix targets rely on the in-process registry only.
#[cfg(not(unix))]
fn try_lock(_file: &File) -> Result<bool> {
    Ok(true)
}
