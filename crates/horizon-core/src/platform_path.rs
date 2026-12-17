//! Paths on the PS Vita, where an absolute path starts with a device (`ux0:/data/horizon`).
//! Rust's Unix rules call only a path starting with `/` absolute, so std reads a device path as
//! relative: `Path::join` keeps the base in front of it and `std::path::absolute` puts the working
//! folder there (`ux0:/data/horizon/ux0:/data/horizon/...`). Elsewhere these are std's own.
use std::io;
use std::path::{Path, PathBuf};

/// The length of a PS Vita device prefix (`ux0:` in `ux0:/data`), as VitaSDK's newlib reads one
/// (`__get_drive`): lowercase letters and digits, then a colon.
pub fn device_len(path: &[u8]) -> Option<usize> {
    let name = path
        .iter()
        .take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        .count();
    (name > 0 && path.get(name) == Some(&b':')).then_some(name + 1)
}

fn is_device_path(path: &Path) -> bool {
    cfg!(target_os = "vita") && device_len(path.as_os_str().as_encoded_bytes()).is_some()
}

/// [`Path::is_absolute`], counting a PS Vita device path as absolute there.
pub fn is_absolute(path: &Path) -> bool {
    is_device_path(path) || path.is_absolute()
}

/// [`std::path::absolute`], leaving a PS Vita device path as it is.
pub fn absolute(path: &Path) -> io::Result<PathBuf> {
    if is_device_path(path) {
        return Ok(path.to_path_buf());
    }
    std::path::absolute(path)
}

/// [`Path::join`], where a PS Vita device path replaces `base` as an absolute one does.
pub fn join(base: &Path, path: &Path) -> PathBuf {
    if is_device_path(path) {
        return path.to_path_buf();
    }
    base.join(path)
}

#[cfg(test)]
mod tests {
    #[test]
    fn device_prefixes_are_read_as_newlib_reads_them() {
        assert_eq!(super::device_len(b"ux0:/data/horizon"), Some(4));
        assert_eq!(super::device_len(b"app0:eboot.bin"), Some(5));
        assert_eq!(super::device_len(b".local/horizon-client"), None);
        assert_eq!(super::device_len(b"/data"), None);
        assert_eq!(super::device_len(b":x"), None);
        assert_eq!(super::device_len(b"Ux0:/x"), None);
    }
}
