//! Finding the prepared files on this computer: the Horizon launcher keeps them for each installed
//! version, `<launcher data>/versions/<tag>/.local/horizon-client/<game version>/`; a game run
//! on its own keeps them in its game folder, `.local/horizon-client/<game version>/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The game version the console plays: Horizon's pin, research-lock.json's.
pub fn game_version() -> String {
    let lock: serde_json::Value =
        serde_json::from_str(include_str!("../../../research-lock.json")).unwrap_or_default();
    lock["minecraft"]["version"]
        .as_str()
        .unwrap_or("26.3")
        .to_owned()
}

/// Whether `dir` is a whole prepared folder: what the console can't make is all there.
pub fn prepared(dir: &Path) -> bool {
    dir.join("horizon-resources.json").is_file() && dir.join("facts.json").is_file()
}

/// The launcher's data folders: the one its location file names (a player may have moved it),
/// then the default one. `HORIZON_LAUNCHER_HOME` comes first, as the launcher reads it.
fn launcher_folders() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if let Some(home) = std::env::var_os("HORIZON_LAUNCHER_HOME").filter(|h| !h.is_empty()) {
        folders.push(PathBuf::from(home));
    }
    let location = std::env::var_os("HORIZON_LAUNCHER_LOCATION_FILE")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            dirs::config_dir().map(|p| p.join("horizon-launcher-location").join("location.json"))
        });
    if let Some(launcher) = location
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|v| v["roots"]["launcher"].as_str().map(PathBuf::from))
    {
        folders.push(launcher);
    }
    if let Some(data) = dirs::data_dir() {
        folders.push(data.join("horizon-launcher"));
    }
    folders
}

/// The prepared folders for `version` that `start` holds or is: a prepared folder itself, a game
/// folder, or a launcher data folder.
fn candidates(start: &Path, version: &str, out: &mut Vec<PathBuf>) {
    let mut push = |dir: PathBuf| {
        if prepared(&dir) && !out.contains(&dir) {
            out.push(dir);
        }
    };
    push(start.to_path_buf());
    push(start.join(".local/horizon-client").join(version));
    if let Ok(versions) = fs::read_dir(start.join("versions")) {
        for tag in versions.flatten() {
            push(tag.path().join(".local/horizon-client").join(version));
        }
    }
}

/// The newest of the prepared folders for `version` in `places`.
fn newest(places: &[PathBuf], version: &str) -> Option<PathBuf> {
    let mut found = Vec::new();
    for place in places {
        candidates(place, version, &mut found);
    }
    found.into_iter().max_by_key(|dir| {
        fs::metadata(dir.join("horizon-resources.json"))
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
    })
}

/// The prepared folder to send: in the folder the player gave (on the command line, or dropped
/// on the program), else the one the launcher prepared last.
pub fn find(given: Option<&Path>, version: &str) -> Option<PathBuf> {
    match given {
        Some(given) => newest(&[given.to_path_buf()], version),
        None => newest(&launcher_folders(), version),
    }
}

/// The folder given on the command line, if any.
pub fn given() -> Option<PathBuf> {
    std::env::args_os().nth(1).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepare(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("facts.json"), b"{}").unwrap();
        fs::write(dir.join("horizon-resources.json"), b"{}").unwrap();
    }

    #[test]
    fn the_launchers_newest_prepared_version_is_found() {
        let home = tempfile::tempdir().unwrap();
        let old = home
            .path()
            .join("versions/nightly-a/.local/horizon-client/26.3");
        let new = home
            .path()
            .join("versions/nightly-b/.local/horizon-client/26.3");
        let other = home
            .path()
            .join("versions/nightly-c/.local/horizon-client/26.2");
        prepare(&old);
        prepare(&other);
        std::thread::sleep(std::time::Duration::from_millis(20));
        prepare(&new);
        // Half prepared: no facts yet.
        let half = home
            .path()
            .join("versions/nightly-d/.local/horizon-client/26.3");
        fs::create_dir_all(&half).unwrap();
        fs::write(half.join("horizon-resources.json"), b"{}").unwrap();

        assert_eq!(newest(&[home.path().to_path_buf()], "26.3"), Some(new));
        assert_eq!(newest(&[home.path().to_path_buf()], "26.4"), None);
        // A game folder, or the prepared folder itself.
        let game = tempfile::tempdir().unwrap();
        let own = game.path().join(".local/horizon-client/26.3");
        prepare(&own);
        assert_eq!(find(Some(game.path()), "26.3"), Some(own.clone()));
        assert_eq!(find(Some(&own), "26.3"), Some(own));
    }
}
