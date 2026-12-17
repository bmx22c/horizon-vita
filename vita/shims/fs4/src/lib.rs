//! The PS Vita stand-in for the `fs4` calls Horizon makes. fs4 reads disk space with `statvfs` and
//! locks with `flock`, neither of which the Vita's newlib has. Space reads as unsupported for now
//! (callers already treat that as unknown); the memory card's real figures come through
//! `sceIoDevctl` later.

use std::io;
use std::path::Path;

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "disk space is not read on the PS Vita yet")
}

/// Space free to this process on the volume holding `path`.
pub fn available_space<P: AsRef<Path>>(path: P) -> io::Result<u64> {
    let _ = path.as_ref();
    Err(unsupported())
}

/// The size of the volume holding `path`.
pub fn total_space<P: AsRef<Path>>(path: P) -> io::Result<u64> {
    let _ = path.as_ref();
    Err(unsupported())
}
