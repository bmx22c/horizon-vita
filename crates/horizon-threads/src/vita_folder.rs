//! A folder's files with their sizes, read in one pass of newlib's `readdir`. The console finds a
//! path by reading its folder entry by entry, so a `stat` of each of 27,000 files took most of
//! the 17 minutes the game files' check took on the console (2026-12-15). vitasdk's `readdir`
//! hands each entry's `SceIoStat` along with its name, which `std::fs::DirEntry::metadata` would
//! look up again by path.

use std::ffi::{CStr, CString, OsString, c_char, c_void};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;

/// vitasdk's `struct dirent`: the entry's `SceIoStat` (88 bytes: `st_mode` at 0, `st_size` at 8,
/// `st_mtime`, a 16-byte `SceDateTime`, at 48), then its name.
#[repr(C)]
struct Dirent {
    stat: [u8; 88],
    name: [c_char; 256],
}

/// `SCE_S_IFREG`: a file.
const IFREG: u32 = 0x2000;

unsafe extern "C" {
    fn opendir(path: *const c_char) -> *mut c_void;
    fn readdir(dir: *mut c_void) -> *const Dirent;
    fn closedir(dir: *mut c_void) -> i32;
}

/// The files in `dir`: name, size and last change (the `SceDateTime`'s bytes, for comparing).
/// `None` when the console can't open the folder.
pub fn files(dir: &Path) -> Option<Vec<(OsString, u64, u128)>> {
    let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: a terminated path; the handle is closed below.
    let handle = unsafe { opendir(path.as_ptr()) };
    if handle.is_null() {
        return None;
    }
    let mut out = Vec::new();
    loop {
        // SAFETY: the handle is open and used by this thread alone.
        let entry = unsafe { readdir(handle) };
        if entry.is_null() {
            break;
        }
        // SAFETY: newlib's entry lives until the next readdir; its name is terminated.
        let (stat, name) = unsafe { (&(*entry).stat, CStr::from_ptr((*entry).name.as_ptr())) };
        let mode = u32::from_le_bytes(stat[0..4].try_into().unwrap());
        if mode & IFREG == 0 {
            continue;
        }
        let size = i64::from_le_bytes(stat[8..16].try_into().unwrap()).max(0) as u64;
        let changed = u128::from_le_bytes(stat[48..64].try_into().unwrap());
        out.push((OsString::from_vec(name.to_bytes().to_vec()), size, changed));
    }
    // SAFETY: opened above, closed once.
    unsafe { closedir(handle) };
    Some(out)
}
