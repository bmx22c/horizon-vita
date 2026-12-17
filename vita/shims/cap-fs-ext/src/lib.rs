//! The PS Vita stand-in for the parts of `cap-fs-ext` Horizon uses, over `horizon-vita-cap-std`.
//! The Vita's storage has no symlinks, so "don't follow symlinks" holds for every open.

use horizon_vita_cap_std::fs::{Dir, Metadata, OpenOptions};
use std::io;
use std::path::Path;

/// Whether an open follows a symlink at the end of the path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FollowSymlinks {
    Yes,
    No,
}

impl FollowSymlinks {
    pub const fn follow(follow: bool) -> Self {
        if follow { Self::Yes } else { Self::No }
    }
}

/// `follow` on open options: accepted, since there is nothing to follow.
pub trait OpenOptionsFollowExt {
    fn follow(&mut self, follow: FollowSymlinks) -> &mut Self;
}

impl OpenOptionsFollowExt for OpenOptions {
    fn follow(&mut self, _follow: FollowSymlinks) -> &mut Self {
        self
    }
}

/// The directory calls `cap-fs-ext` adds that Horizon uses.
pub trait DirExt {
    /// Opens a subdirectory; with no symlinks this is [`Dir::open_dir`].
    fn open_dir_nofollow<P: AsRef<Path>>(&self, path: P) -> io::Result<Dir>;
    /// Removes a file; with no symlinks this is [`Dir::remove_file`].
    fn remove_file_or_symlink<P: AsRef<Path>>(&self, path: P) -> io::Result<()>;
}

impl DirExt for Dir {
    fn open_dir_nofollow<P: AsRef<Path>>(&self, path: P) -> io::Result<Dir> {
        self.open_dir(path)
    }

    fn remove_file_or_symlink<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
        self.remove_file(path)
    }
}

/// A file's device and index numbers, as `cap-fs-ext` offers them on every system.
pub trait MetadataExt {
    fn dev(&self) -> u64;
    fn ino(&self) -> u64;
    fn nlink(&self) -> u64;
}

#[cfg(unix)]
impl MetadataExt for Metadata {
    fn dev(&self) -> u64 {
        std::os::unix::fs::MetadataExt::dev(self.as_std())
    }
    fn ino(&self) -> u64 {
        std::os::unix::fs::MetadataExt::ino(self.as_std())
    }
    fn nlink(&self) -> u64 {
        std::os::unix::fs::MetadataExt::nlink(self.as_std())
    }
}
