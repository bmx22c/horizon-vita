//! Copying over USB: the player opens the PS Vita's memory card on this computer (VitaShell's USB
//! mode, or a card reader), points the sender at it, and the files the console takes over Wi-Fi
//! ([`crate::send::paths`]) are copied into `horizon-mc-data/` at its top, where the game reads
//! them.
//!
//! - A file already there with this computer's size and time is kept; one with the same size and
//!   another time is read and kept when its bytes match (a copy made over FTP or Wi-Fi), so a
//!   second copy writes only what changed.
//! - Each file is written to `<name>.partial`, then renamed over the old one; a stopped copy
//!   leaves no half file under a real name.
//! - `horizon-resources.json`, the game's sign that the folder is whole, is removed before the
//!   first file is written and copied last.
//! - The PS Vita can't open a folder more than [`MAX_DEPTH`] levels below `ux0:`; a file deeper
//!   than that is left out, as the console leaves it out over Wi-Fi.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::text::trf;

/// The game's folder at the top of the memory card (`ux0:horizon-mc-data`).
pub const FOLDER: &str = "horizon-mc-data";
/// How many folders deep below `ux0:` the PS Vita opens.
pub const MAX_DEPTH: usize = 10;
/// The sign of the folder being whole, copied last.
const MANIFEST: &str = "horizon-resources.json";
/// How far apart two times may be and still be the same: FAT keeps times to 2 seconds.
const SAME_TIME: Duration = Duration::from_secs(2);

#[derive(Clone, PartialEq, Debug)]
pub enum CopyStatus {
    /// Looking at what the card already holds: files looked at, of how many.
    Checking {
        done: usize,
        total: usize,
    },
    /// Writing: bytes written of how many.
    Copying {
        done: u64,
        total: u64,
    },
    /// Done: files written, files kept as they were, files too deep for the console.
    Copied {
        written: usize,
        kept: usize,
        too_deep: usize,
    },
    Failed(String),
}

/// One copy, on a thread of its own; it stops when dropped.
pub struct Copy {
    status: Arc<Mutex<CopyStatus>>,
    stop: Arc<AtomicBool>,
    /// The memory card's top folder.
    pub card: PathBuf,
}

impl Copy {
    /// Starts copying the prepared files at `resources` to the memory card at `card`.
    pub fn start(resources: PathBuf, card: PathBuf) -> Copy {
        let status = Arc::new(Mutex::new(CopyStatus::Checking { done: 0, total: 0 }));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, flag, to) = (status.clone(), stop.clone(), card.clone());
        std::thread::spawn(move || {
            let result = copy(&resources, &to, &|s| *shared.lock().unwrap() = s, &flag);
            if let Err(error) = result {
                *shared.lock().unwrap() = CopyStatus::Failed(error);
            }
        });
        Copy { status, stop, card }
    }

    pub fn status(&self) -> CopyStatus {
        self.status.lock().unwrap().clone()
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

/// Whether `dir` looks like the top of a PS Vita memory card (`ux0:`): its `app` folder, and its
/// `id.dat`, `license` or `sce_sys`.
pub fn looks_like_card(dir: &Path) -> bool {
    dir.join("app").is_dir()
        && (dir.join("id.dat").is_file()
            || dir.join("license").is_dir()
            || dir.join("sce_sys").is_dir())
}

/// The card's top for a folder the player chose: the folder itself, or the card holding it when
/// they chose `horizon-mc-data` or another folder inside the card.
pub fn card_of(chosen: &Path) -> PathBuf {
    chosen
        .ancestors()
        .find(|dir| looks_like_card(dir))
        .unwrap_or_else(|| {
            if chosen.file_name().is_some_and(|name| name == FOLDER) {
                chosen.parent().unwrap_or(chosen)
            } else {
                chosen
            }
        })
        .to_path_buf()
}

/// The PS Vita memory cards open on this computer now.
pub fn cards() -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        places.extend((b'D'..=b'Z').map(|letter| PathBuf::from(format!("{}:\\", letter as char))));
    } else {
        let user = std::env::var_os("USER").unwrap_or_default();
        for parent in [
            Path::new("/run/media").join(&user),
            Path::new("/media").join(&user),
            PathBuf::from("/media"),
            PathBuf::from("/mnt"),
            PathBuf::from("/Volumes"),
        ] {
            if let Ok(entries) = fs::read_dir(&parent) {
                places.extend(entries.flatten().map(|e| e.path()));
            }
        }
    }
    places.retain(|dir| looks_like_card(dir));
    places.dedup();
    places
}

/// How many folders below the card's top the file at `relative` in [`FOLDER`] sits in.
fn depth(relative: &str) -> usize {
    // FOLDER itself, then each of the path's folders.
    1 + relative.matches('/').count()
}

/// Copies the files at `resources` that go to the console into `card`'s [`FOLDER`].
fn copy(
    resources: &Path,
    card: &Path,
    status: &dyn Fn(CopyStatus),
    stop: &AtomicBool,
) -> Result<(), String> {
    let stopped = || {
        if stop.load(Relaxed) {
            Err(crate::text::tr("Stopped.").to_owned())
        } else {
            Ok(())
        }
    };
    let failed = |what: &Path, error: std::io::Error| {
        trf(
            "{path}: {error}",
            &[
                ("path", &what.display().to_string()),
                ("error", &error.to_string()),
            ],
        )
    };
    let paths = crate::send::paths(resources)?;
    let listed = paths.len();
    let paths: Vec<String> = paths
        .into_iter()
        .filter(|p| depth(p) <= MAX_DEPTH)
        .collect();
    let too_deep = listed - paths.len();
    let target = card.join(FOLDER);
    let total = paths.len();
    let mut wanted = Vec::new();
    for (n, relative) in paths.iter().enumerate() {
        stopped()?;
        if n % 64 == 0 {
            status(CopyStatus::Checking { done: n, total });
        }
        let from = resources.join(relative);
        let to = target.join(relative);
        if !same(&from, &to).map_err(|e| failed(&from, e))? {
            wanted.push(relative.as_str());
        }
    }
    // A folder that changes at all is not whole until its manifest comes back, last.
    if !wanted.is_empty() && wanted.last() != Some(&MANIFEST) {
        wanted.push(MANIFEST);
    }
    let kept = total - wanted.len();
    let total_bytes: u64 = wanted
        .iter()
        .map(|p| fs::metadata(resources.join(p)).map_or(0, |m| m.len()))
        .sum();
    status(CopyStatus::Copying {
        done: 0,
        total: total_bytes,
    });
    if !wanted.is_empty() {
        let manifest = target.join(MANIFEST);
        match fs::remove_file(&manifest) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(failed(&manifest, e)),
            _ => {}
        }
    }
    let mut buffer = vec![0; 1 << 20];
    let mut done = 0u64;
    for relative in &wanted {
        stopped()?;
        let from = resources.join(relative);
        let to = target.join(relative);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| failed(parent, e))?;
        }
        let partial = PathBuf::from(format!("{}.partial", to.display()));
        let result = write(&from, &partial, &mut buffer, &mut |n| {
            done += n;
            status(CopyStatus::Copying {
                done: done.min(total_bytes),
                total: total_bytes,
            });
            stopped()
        });
        if let Err(error) = result {
            let _ = fs::remove_file(&partial);
            return Err(error);
        }
        fs::rename(&partial, &to).map_err(|e| failed(&to, e))?;
    }
    status(CopyStatus::Copied {
        written: wanted.len(),
        kept,
        too_deep,
    });
    Ok(())
}

/// Whether `to` already holds `from`: the same size and time, or the same size and bytes (its
/// time is set to `from`'s then, so the next look needs no reading).
fn same(from: &Path, to: &Path) -> std::io::Result<bool> {
    let source = fs::metadata(from)?;
    let Ok(here) = fs::metadata(to) else {
        return Ok(false);
    };
    if !here.is_file() || here.len() != source.len() {
        return Ok(false);
    }
    let (a, b) = (
        source.modified()?,
        here.modified().unwrap_or(SystemTime::UNIX_EPOCH),
    );
    let apart = a
        .duration_since(b)
        .or_else(|_| b.duration_since(a))
        .unwrap_or_default();
    if apart <= SAME_TIME {
        return Ok(true);
    }
    let (mut x, mut y) = (fs::File::open(from)?, fs::File::open(to)?);
    let (mut bx, mut by) = (vec![0; 256 * 1024], vec![0; 256 * 1024]);
    loop {
        let n = read_full(&mut x, &mut bx)?;
        let m = read_full(&mut y, &mut by)?;
        if n != m || bx[..n] != by[..m] {
            return Ok(false);
        }
        if n == 0 {
            break;
        }
    }
    drop(y);
    let _ = fs::File::options()
        .write(true)
        .open(to)
        .and_then(|f| f.set_modified(a));
    Ok(true)
}

/// Fills `buffer` from `file` as far as the file goes; the bytes read.
fn read_full(file: &mut fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// Writes `from` to `to` with `from`'s time, telling `progress` each piece's bytes; `progress`
/// stops the copy with its error.
fn write(
    from: &Path,
    to: &Path,
    buffer: &mut [u8],
    progress: &mut dyn FnMut(u64) -> Result<(), String>,
) -> Result<(), String> {
    let error = |path: &Path, e: std::io::Error| {
        trf(
            "{path}: {error}",
            &[
                ("path", &path.display().to_string()),
                ("error", &e.to_string()),
            ],
        )
    };
    let mut source = fs::File::open(from).map_err(|e| error(from, e))?;
    let time = source.metadata().and_then(|m| m.modified()).ok();
    let mut out = fs::File::create(to).map_err(|e| error(to, e))?;
    loop {
        let n = source.read(buffer).map_err(|e| error(from, e))?;
        if n == 0 {
            break;
        }
        out.write_all(&buffer[..n]).map_err(|e| error(to, e))?;
        progress(n as u64)?;
    }
    if let Some(time) = time {
        out.set_modified(time).map_err(|e| error(to, e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, relative: &str, bytes: &[u8]) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn run(resources: &Path, card: &Path) -> CopyStatus {
        let last = Mutex::new(None);
        copy(
            resources,
            card,
            &|s| *last.lock().unwrap() = Some(s),
            &AtomicBool::new(false),
        )
        .unwrap();
        last.into_inner().unwrap().unwrap()
    }

    #[test]
    fn the_sent_files_go_into_the_card_then_only_what_changed() {
        let prepared = tempfile::tempdir().unwrap();
        let card = tempfile::tempdir().unwrap();
        let (from, to) = (prepared.path(), card.path().join(FOLDER));
        put(from, "facts.json", b"{\"facts\":1}");
        put(from, "assets/minecraft/sounds.json", b"{}");
        put(from, "classes/Oracle.class", b"no");
        put(from, "horizon-data.bin", b"this computer's");
        put(from, "a/b/c/d/e/f/g/h/i/deep.json", b"9 folders: level 10");
        put(from, "a/b/c/d/e/f/g/h/i/j/deeper.json", b"level 11");
        put(from, MANIFEST, b"{\"schema\":7}");
        // A copy made by hand before: same bytes, another time.
        put(&to, "assets/minecraft/sounds.json", b"{}");
        fs::File::options()
            .write(true)
            .open(to.join("assets/minecraft/sounds.json"))
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
            .unwrap();

        assert_eq!(
            run(from, card.path()),
            CopyStatus::Copied {
                written: 3,
                kept: 1,
                too_deep: 1
            }
        );
        assert_eq!(fs::read(to.join("facts.json")).unwrap(), b"{\"facts\":1}");
        assert_eq!(fs::read(to.join(MANIFEST)).unwrap(), b"{\"schema\":7}");
        assert!(to.join("a/b/c/d/e/f/g/h/i/deep.json").is_file());
        for left in [
            "classes/Oracle.class",
            "horizon-data.bin",
            "a/b/c/d/e/f/g/h/i/j/deeper.json",
            "facts.json.partial",
        ] {
            assert!(!to.join(left).exists(), "{left}");
        }

        // Again: nothing to write. Then one file changes, and the manifest comes back after it.
        assert_eq!(
            run(from, card.path()),
            CopyStatus::Copied {
                written: 0,
                kept: 4,
                too_deep: 1
            }
        );
        put(from, "facts.json", b"{\"facts\":22}");
        assert_eq!(
            run(from, card.path()),
            CopyStatus::Copied {
                written: 2,
                kept: 2,
                too_deep: 1
            }
        );
        assert_eq!(fs::read(to.join("facts.json")).unwrap(), b"{\"facts\":22}");
        assert!(to.join(MANIFEST).is_file());
    }

    #[test]
    fn a_folder_inside_the_card_leads_to_its_top() {
        let card = tempfile::tempdir().unwrap();
        fs::create_dir_all(card.path().join("app")).unwrap();
        fs::create_dir_all(card.path().join("license")).unwrap();
        fs::create_dir_all(card.path().join("data/horizon")).unwrap();
        assert!(looks_like_card(card.path()));
        assert_eq!(card_of(card.path()), card.path());
        assert_eq!(card_of(&card.path().join("data/horizon")), card.path());
        // Not a card: horizon-mc-data still leads to the folder holding it.
        let other = tempfile::tempdir().unwrap();
        assert!(!looks_like_card(other.path()));
        assert_eq!(card_of(&other.path().join(FOLDER)), other.path());
        assert_eq!(card_of(other.path()), other.path());
    }
}
