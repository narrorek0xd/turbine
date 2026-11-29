//! Read-only memory maps of closed (immutable) `.xd` files.
//!
//! The only place in `turbine::entitystore` allowed to use `unsafe`; every block
//! carries a `// SAFETY:` comment.
#![allow(unsafe_code)]

use memmap2::Mmap;
use std::fs::File;
use std::io;

/// Maps a whole closed log file read-only.
///
/// Must only be called for files that are no longer written to: every `.xd`
/// file except the last one. Empty files cannot be mapped portably, so the
/// caller reads those with `pread` instead.
pub(crate) fn map_immutable(file: &File) -> io::Result<Mmap> {
    // SAFETY: memmap2 requires that the file is not truncated or modified
    // while the map is alive, otherwise reads are undefined behaviour (SIGBUS
    // on truncation). Xodus never modifies a log file once the next file has
    // been started (only the last file is ever appended to, and only GC
    // deletes whole files). Other processes are excluded by the `xd.lck`
    // lock held for the lifetime of the environment, and GC (M6) drops the
    // map before deleting a file. The map is read-only, so we never write
    // through it either.
    unsafe { Mmap::map(file) }
}
