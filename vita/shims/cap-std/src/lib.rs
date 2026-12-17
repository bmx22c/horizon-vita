//! The PS Vita stand-in for the parts of `cap-std` Horizon uses.
//!
//! `cap-std` opens everything relative to a directory handle with the `*at` calls (`openat`,
//! `fstatat`, `unlinkat`...), so a path can't climb out of its directory, through `..` or a symlink.
//! The Vita's newlib has none of those calls, and it can't open a directory as a file. Here a
//! [`fs::Dir`] is its path instead, and every path given to it is resolved by name inside that
//! directory: `..` may not climb above it, and absolute paths are refused. The Vita's storage
//! (exFAT on `ux0:` and the memory cards) has no symlinks, so resolving names this way confines
//! a path as tightly as `cap-std` does. Do not use this crate on a system with symlinks.

use std::io;
use std::path::{Component, Path, PathBuf};

/// The authority to open a directory by its full path, as in `cap-std`.
#[derive(Clone, Copy, Debug)]
pub struct AmbientAuthority(());

/// Grants [`AmbientAuthority`].
pub const fn ambient_authority() -> AmbientAuthority {
    AmbientAuthority(())
}

fn escape(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("a path outside its directory was refused: {}", path.display()),
    )
}

/// `path` resolved inside `root`: `.` is skipped, `..` steps back but never above `root`, and an
/// absolute path (or a Windows prefix) is refused. The empty path names `root` itself.
pub(crate) fn confine(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                // A drive name such as `ux0:` inside a relative path would leave the directory.
                if part.to_str().is_some_and(|text| text.contains(':')) {
                    return Err(escape(path));
                }
                parts.push(part);
            },
            Component::CurDir => {},
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return Err(escape(path));
                }
            },
            Component::RootDir | Component::Prefix(_) => return Err(escape(path)),
        }
    }
    let mut full = root.to_path_buf();
    full.extend(parts);
    Ok(full)
}

pub mod fs {
    //! Directories, files and their options and metadata.

    use super::{AmbientAuthority, confine};
    use std::io::{self, Read, Seek, SeekFrom, Write};
    use std::path::{Path, PathBuf};

    pub use std::fs::{FileType, Permissions};

    /// A directory, by its path; see the crate's documentation for how paths are confined.
    #[derive(Debug)]
    pub struct Dir {
        path: PathBuf,
    }

    impl Dir {
        /// Opens the directory at `path`, which must exist and be a directory.
        pub fn open_ambient_dir<P: AsRef<Path>>(path: P, _: AmbientAuthority) -> io::Result<Self> {
            let path = path.as_ref().to_path_buf();
            if !std::fs::metadata(&path)?.is_dir() {
                return Err(io::Error::new(io::ErrorKind::NotADirectory, path.display().to_string()));
            }
            Ok(Self { path })
        }

        /// Creates the directory at `path` and its missing parents.
        pub fn create_ambient_dir_all<P: AsRef<Path>>(path: P, _: AmbientAuthority) -> io::Result<()> {
            std::fs::create_dir_all(path)
        }

        fn at(&self, path: impl AsRef<Path>) -> io::Result<PathBuf> {
            confine(&self.path, path.as_ref())
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            Ok(Self { path: self.path.clone() })
        }

        pub fn open<P: AsRef<Path>>(&self, path: P) -> io::Result<File> {
            self.open_with(path, OpenOptions::new().read(true))
        }

        pub fn open_with<P: AsRef<Path>>(&self, path: P, options: &OpenOptions) -> io::Result<File> {
            options.std.open(self.at(path)?).map(File::from_std)
        }

        pub fn create<P: AsRef<Path>>(&self, path: P) -> io::Result<File> {
            self.open_with(path, OpenOptions::new().write(true).create(true).truncate(true))
        }

        pub fn open_dir<P: AsRef<Path>>(&self, path: P) -> io::Result<Self> {
            let path = self.at(path)?;
            if !std::fs::metadata(&path)?.is_dir() {
                return Err(io::Error::new(io::ErrorKind::NotADirectory, path.display().to_string()));
            }
            Ok(Self { path })
        }

        pub fn create_dir<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
            std::fs::create_dir(self.at(path)?)
        }

        pub fn create_dir_all<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
            std::fs::create_dir_all(self.at(path)?)
        }

        pub fn create_dir_with<P: AsRef<Path>>(&self, path: P, builder: &DirBuilder) -> io::Result<()> {
            let path = self.at(path)?;
            if builder.recursive { std::fs::create_dir_all(path) } else { std::fs::create_dir(path) }
        }

        pub fn metadata<P: AsRef<Path>>(&self, path: P) -> io::Result<Metadata> {
            std::fs::metadata(self.at(path)?).map(Metadata)
        }

        /// The same as [`Dir::metadata`]: there are no symlinks to stop at.
        pub fn symlink_metadata<P: AsRef<Path>>(&self, path: P) -> io::Result<Metadata> {
            std::fs::symlink_metadata(self.at(path)?).map(Metadata)
        }

        pub fn dir_metadata(&self) -> io::Result<Metadata> {
            std::fs::metadata(&self.path).map(Metadata)
        }

        pub fn exists<P: AsRef<Path>>(&self, path: P) -> bool {
            self.at(path).is_ok_and(|path| path.exists())
        }

        pub fn try_exists<P: AsRef<Path>>(&self, path: P) -> io::Result<bool> {
            self.at(path)?.try_exists()
        }

        pub fn is_file<P: AsRef<Path>>(&self, path: P) -> bool {
            self.at(path).is_ok_and(|path| path.is_file())
        }

        pub fn is_dir<P: AsRef<Path>>(&self, path: P) -> bool {
            self.at(path).is_ok_and(|path| path.is_dir())
        }

        pub fn read<P: AsRef<Path>>(&self, path: P) -> io::Result<Vec<u8>> {
            std::fs::read(self.at(path)?)
        }

        pub fn read_to_string<P: AsRef<Path>>(&self, path: P) -> io::Result<String> {
            std::fs::read_to_string(self.at(path)?)
        }

        pub fn write<P: AsRef<Path>, C: AsRef<[u8]>>(&self, path: P, contents: C) -> io::Result<()> {
            std::fs::write(self.at(path)?, contents)
        }

        pub fn remove_file<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
            std::fs::remove_file(self.at(path)?)
        }

        pub fn remove_dir<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
            std::fs::remove_dir(self.at(path)?)
        }

        pub fn remove_dir_all<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
            std::fs::remove_dir_all(self.at(path)?)
        }

        /// Removes this (empty) directory.
        pub fn remove_open_dir(self) -> io::Result<()> {
            std::fs::remove_dir(&self.path)
        }

        /// Removes this directory and everything in it.
        pub fn remove_open_dir_all(self) -> io::Result<()> {
            std::fs::remove_dir_all(&self.path)
        }

        pub fn rename<P: AsRef<Path>, Q: AsRef<Path>>(&self, from: P, to_dir: &Self, to: Q) -> io::Result<()> {
            std::fs::rename(self.at(from)?, to_dir.at(to)?)
        }

        pub fn copy<P: AsRef<Path>, Q: AsRef<Path>>(&self, from: P, to_dir: &Self, to: Q) -> io::Result<u64> {
            std::fs::copy(self.at(from)?, to_dir.at(to)?)
        }

        pub fn set_permissions<P: AsRef<Path>>(&self, path: P, permissions: Permissions) -> io::Result<()> {
            std::fs::set_permissions(self.at(path)?, permissions)
        }

        /// `path` with `.` and `..` resolved, relative to this directory, as in `cap-std`.
        pub fn canonicalize<P: AsRef<Path>>(&self, path: P) -> io::Result<PathBuf> {
            let full = self.at(path)?;
            std::fs::metadata(&full)?;
            Ok(full.strip_prefix(&self.path).map(Path::to_path_buf).unwrap_or_default())
        }

        pub fn entries(&self) -> io::Result<ReadDir> {
            Ok(ReadDir { inner: std::fs::read_dir(&self.path)?, dir: self.path.clone() })
        }

        pub fn read_dir<P: AsRef<Path>>(&self, path: P) -> io::Result<ReadDir> {
            let dir = self.at(path)?;
            Ok(ReadDir { inner: std::fs::read_dir(&dir)?, dir })
        }
    }

    /// A directory's entries.
    pub struct ReadDir {
        inner: std::fs::ReadDir,
        dir: PathBuf,
    }

    impl Iterator for ReadDir {
        type Item = io::Result<DirEntry>;

        fn next(&mut self) -> Option<Self::Item> {
            self.inner.next().map(|entry| entry.map(|inner| DirEntry { inner, dir: self.dir.clone() }))
        }
    }

    /// One entry of a [`ReadDir`].
    pub struct DirEntry {
        inner: std::fs::DirEntry,
        dir: PathBuf,
    }

    impl DirEntry {
        pub fn file_name(&self) -> std::ffi::OsString {
            self.inner.file_name()
        }

        pub fn file_type(&self) -> io::Result<FileType> {
            self.inner.file_type()
        }

        pub fn metadata(&self) -> io::Result<Metadata> {
            self.inner.metadata().map(Metadata)
        }

        pub fn open(&self) -> io::Result<File> {
            std::fs::File::open(self.inner.path()).map(File::from_std)
        }

        pub fn open_dir(&self) -> io::Result<Dir> {
            Dir { path: self.dir.clone() }.open_dir(self.inner.file_name())
        }

        pub fn remove_file(&self) -> io::Result<()> {
            std::fs::remove_file(self.inner.path())
        }

        pub fn remove_dir(&self) -> io::Result<()> {
            std::fs::remove_dir(self.inner.path())
        }
    }

    /// A file opened through a [`Dir`].
    #[derive(Debug)]
    pub struct File {
        std: std::fs::File,
    }

    impl File {
        pub fn from_std(std: std::fs::File) -> Self {
            Self { std }
        }

        pub fn into_std(self) -> std::fs::File {
            self.std
        }

        pub fn metadata(&self) -> io::Result<Metadata> {
            self.std.metadata().map(Metadata)
        }

        pub fn sync_all(&self) -> io::Result<()> {
            self.std.sync_all()
        }

        pub fn sync_data(&self) -> io::Result<()> {
            self.std.sync_data()
        }

        pub fn set_len(&self, size: u64) -> io::Result<()> {
            self.std.set_len(size)
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            self.std.try_clone().map(Self::from_std)
        }

        pub fn set_permissions(&self, permissions: Permissions) -> io::Result<()> {
            self.std.set_permissions(permissions)
        }
    }

    impl Read for File {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.std.read(buf)
        }
    }

    impl Read for &File {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            (&self.std).read(buf)
        }
    }

    impl Write for File {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.std.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.std.flush()
        }
    }

    impl Write for &File {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            (&self.std).write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            (&self.std).flush()
        }
    }

    impl Seek for File {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.std.seek(pos)
        }
    }

    impl Seek for &File {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            (&self.std).seek(pos)
        }
    }

    /// How [`Dir::open_with`] opens a file.
    #[derive(Clone, Debug)]
    pub struct OpenOptions {
        std: std::fs::OpenOptions,
    }

    impl Default for OpenOptions {
        fn default() -> Self {
            Self::new()
        }
    }

    impl OpenOptions {
        pub fn new() -> Self {
            Self { std: std::fs::OpenOptions::new() }
        }
        pub fn read(&mut self, read: bool) -> &mut Self {
            self.std.read(read);
            self
        }
        pub fn write(&mut self, write: bool) -> &mut Self {
            self.std.write(write);
            self
        }
        pub fn append(&mut self, append: bool) -> &mut Self {
            self.std.append(append);
            self
        }
        pub fn truncate(&mut self, truncate: bool) -> &mut Self {
            self.std.truncate(truncate);
            self
        }
        pub fn create(&mut self, create: bool) -> &mut Self {
            self.std.create(create);
            self
        }
        pub fn create_new(&mut self, create_new: bool) -> &mut Self {
            self.std.create_new(create_new);
            self
        }
    }

    /// Unix permission bits and open flags: the Vita has neither, so both are accepted and ignored.
    pub trait OpenOptionsExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
        fn custom_flags(&mut self, flags: i32) -> &mut Self;
    }

    impl OpenOptionsExt for OpenOptions {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
        fn custom_flags(&mut self, _flags: i32) -> &mut Self {
            self
        }
    }

    /// How [`Dir::create_dir_with`] creates a directory.
    #[derive(Clone, Debug, Default)]
    pub struct DirBuilder {
        recursive: bool,
    }

    impl DirBuilder {
        pub fn new() -> Self {
            Self::default()
        }
        pub fn recursive(&mut self, recursive: bool) -> &mut Self {
            self.recursive = recursive;
            self
        }
    }

    /// Unix permission bits for new directories: none on the Vita, accepted and ignored.
    pub trait DirBuilderExt {
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl DirBuilderExt for DirBuilder {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    /// A file's or directory's metadata.
    #[derive(Clone, Debug)]
    pub struct Metadata(pub(crate) std::fs::Metadata);

    impl Metadata {
        pub fn from_std(std: std::fs::Metadata) -> Self {
            Self(std)
        }
        pub fn file_type(&self) -> FileType {
            self.0.file_type()
        }
        pub fn is_dir(&self) -> bool {
            self.0.is_dir()
        }
        pub fn is_file(&self) -> bool {
            self.0.is_file()
        }
        pub fn is_symlink(&self) -> bool {
            self.0.is_symlink()
        }
        #[allow(clippy::len_without_is_empty)]
        pub fn len(&self) -> u64 {
            self.0.len()
        }
        pub fn permissions(&self) -> Permissions {
            self.0.permissions()
        }
        pub fn modified(&self) -> io::Result<crate::time::SystemTime> {
            self.0.modified().map(crate::time::SystemTime::from_std)
        }
        pub fn accessed(&self) -> io::Result<crate::time::SystemTime> {
            self.0.accessed().map(crate::time::SystemTime::from_std)
        }
        pub fn created(&self) -> io::Result<crate::time::SystemTime> {
            self.0.created().map(crate::time::SystemTime::from_std)
        }
        /// The standard library's metadata, for the device and index numbers.
        pub fn as_std(&self) -> &std::fs::Metadata {
            &self.0
        }
    }

    /// Unix ownership and mode, as `cap-std` offers them; the Vita reports what its newlib does.
    pub trait MetadataExt {
        fn dev(&self) -> u64;
        fn ino(&self) -> u64;
        fn mode(&self) -> u32;
        fn nlink(&self) -> u64;
        fn uid(&self) -> u32;
        fn gid(&self) -> u32;
    }

    #[cfg(unix)]
    impl MetadataExt for Metadata {
        fn dev(&self) -> u64 {
            std::os::unix::fs::MetadataExt::dev(&self.0)
        }
        fn ino(&self) -> u64 {
            std::os::unix::fs::MetadataExt::ino(&self.0)
        }
        fn mode(&self) -> u32 {
            std::os::unix::fs::MetadataExt::mode(&self.0)
        }
        fn nlink(&self) -> u64 {
            std::os::unix::fs::MetadataExt::nlink(&self.0)
        }
        fn uid(&self) -> u32 {
            std::os::unix::fs::MetadataExt::uid(&self.0)
        }
        fn gid(&self) -> u32 {
            std::os::unix::fs::MetadataExt::gid(&self.0)
        }
    }
}

pub mod time {
    //! Times as `cap-std` hands them out.

    use std::time::Duration;

    /// A point in wall-clock time.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct SystemTime(std::time::SystemTime);

    impl SystemTime {
        pub fn from_std(std: std::time::SystemTime) -> Self {
            Self(std)
        }
        pub fn into_std(self) -> std::time::SystemTime {
            self.0
        }
        pub fn duration_since(&self, earlier: Self) -> Result<Duration, std::time::SystemTimeError> {
            self.0.duration_since(earlier.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fs::Dir;
    use super::{ambient_authority, confine};
    use std::path::Path;

    #[test]
    fn paths_stay_inside_their_directory() {
        let root = Path::new("ux0:data/horizon");
        assert_eq!(confine(root, Path::new("mods/a.toml")).unwrap(), root.join("mods/a.toml"));
        assert_eq!(confine(root, Path::new("mods/../b")).unwrap(), root.join("b"));
        assert_eq!(confine(root, Path::new("./c")).unwrap(), root.join("c"));
        assert_eq!(confine(root, Path::new("")).unwrap(), root.to_path_buf());
        for escaping in ["..", "a/../..", "../horizon/x", "/etc/passwd", "ux0:/tai/config.txt", "a/ur0:x"] {
            assert!(confine(root, Path::new(escaping)).is_err(), "{escaping} was not refused");
        }
    }

    #[test]
    fn a_directory_reads_and_writes_only_below_itself() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join("inner")).unwrap();
        std::fs::write(outside.path().join("secret"), b"no").unwrap();
        let dir = Dir::open_ambient_dir(outside.path().join("inner"), ambient_authority()).unwrap();
        dir.write("note", b"yes").unwrap();
        assert_eq!(dir.read("note").unwrap(), b"yes");
        assert_eq!(std::fs::read(outside.path().join("inner/note")).unwrap(), b"yes");
        assert!(dir.read("../secret").is_err());
        assert!(!dir.exists("../secret"));
        dir.create_dir("sub").unwrap();
        let sub = dir.open_dir("sub").unwrap();
        assert!(sub.write("../../escape", b"x").is_err());
        assert!(!outside.path().join("escape").exists());
        assert_eq!(dir.canonicalize("sub/../note").unwrap(), Path::new("note"));
    }
}
