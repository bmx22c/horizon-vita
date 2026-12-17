//! The PS Vita's own download of the pinned Minecraft version's files, for the signed-in account
//! that owns Minecraft: Java Edition, as the launcher gets them (launcher/src/mojang.rs): the
//! version file, the client jar and the assets the game plays (sounds, the panorama, fonts,
//! languages, the built-in packs), each checked against the sha1 Mojang lists (the version file
//! against research-lock.json's). The jar's `assets/`, `data/` and `pack.png` are then unpacked
//! into the prepared resources, `.local/horizon-client/<version>`, in the layout horizon-prepare
//! writes (`extract_client_resources`, `sounds::add_assets`), so the game reads them unchanged.
//!
//! The rest of a preparation runs Mojang's own code in Java (the exporters: block facts, world
//! generation tables, models...), which the console can't: those files come from the player's
//! own computer, sent by Horizon Vita Sender (`vita/sender`), a small program of
//! its own. The console listens for its announcement on [`DISCOVERY_PORT`],
//! takes the list of files and each file over HTTP, checked against its SHA-256, and writes
//! `horizon-resources.json` last. Nothing of Mojang's is part of Horizon.
//!
//! A download stopped half way keeps what it finished: the next one checks what is there (a jar
//! member by its size and CRC, an asset by its size, written whole) and fetches only the rest.

use serde_json::Value;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The version Horizon pins, its version files' sha1s and its client's.
const LOCK: &str = include_str!("../../../research-lock.json");
const OBJECTS: &str = "https://resources.download.minecraft.net";
/// Assets downloaded at a time: thousands of small files, each a request of its own.
const JOBS: usize = 4;
/// The UDP port the sender answers the console's question on (vita/sender/src/send.rs
/// `DISCOVERY_PORT`).
pub const DISCOVERY_PORT: u16 = 47731;
const SEND_PREFIX: &str = "/horizon-vita/1/";

/// What a download is doing, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Version,
    Game,
    Index,
    Unpack,
    Check,
    Assets,
    /// Listening for Horizon Vita Sender on a computer.
    Searching,
    /// Checking which of its files the console already has.
    Compare,
    /// Taking the files from it.
    Receive,
}

impl Stage {
    /// The share of the whole download this stage covers, from and to.
    fn span(self) -> (f32, f32) {
        match self {
            Stage::Version => (0.0, 0.01),
            Stage::Game => (0.01, 0.2),
            Stage::Index => (0.2, 0.21),
            Stage::Unpack => (0.21, 0.5),
            Stage::Check => (0.5, 0.52),
            Stage::Assets => (0.52, 1.0),
            // The computer's part has a bar of its own.
            Stage::Searching | Stage::Compare | Stage::Receive => (0.0, 1.0),
        }
    }

    /// What the stage does, a translation key.
    pub fn label(self) -> &'static str {
        match self {
            Stage::Version => "Asking Mojang for the game…",
            Stage::Game => "Downloading the game",
            Stage::Index => "Reading the list of sounds",
            Stage::Unpack => "Unpacking the game",
            Stage::Check => "Checking the sounds already here",
            Stage::Assets => "Downloading sounds, fonts and languages",
            Stage::Searching => "Waiting for your computer",
            Stage::Compare => "Checking the files already here",
            Stage::Receive => "Receiving from your computer",
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Idle,
    /// `done` of `total`, bytes when `bytes` and files otherwise; `item` is the file at hand.
    Running {
        stage: Stage,
        done: u64,
        total: u64,
        bytes: bool,
        item: String,
    },
    Done,
    Cancelled,
    Failed(String),
}

impl State {
    /// How far the whole download is, from 0 to 1.
    pub fn fraction(&self) -> f32 {
        match self {
            State::Running {
                stage, done, total, ..
            } => {
                let (from, to) = stage.span();
                let part = if *total == 0 {
                    0.0
                } else {
                    (*done as f32 / *total as f32).min(1.0)
                };
                from + (to - from) * part
            }
            State::Done => 1.0,
            _ => 0.0,
        }
    }
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static CANCEL: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);

/// The download's state now.
pub fn state() -> State {
    STATE.lock().unwrap().clone()
}

/// Whether a download is under way.
pub fn running() -> bool {
    RUNNING.load(Relaxed)
}

/// Stops the download under way between two pieces; what it finished stays.
pub fn cancel() {
    CANCEL.store(true, Relaxed);
}

fn set(state: State) {
    *STATE.lock().unwrap() = state;
}

/// Pins from research-lock.json: the version, its version files' sha1s (the first is current)
/// and its client jar's.
struct Pins {
    version: String,
    manifests: Vec<String>,
    client_sha1: String,
}

fn pins() -> Pins {
    let lock: Value = serde_json::from_str(LOCK).expect("research-lock.json is JSON");
    let game = &lock["minecraft"];
    let text = |key: &str| game[key].as_str().expect("a pinned sha1").to_owned();
    let mut manifests = vec![text("manifest_sha1")];
    manifests.extend(
        game["accepted_manifest_sha1"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    Pins {
        version: text("version"),
        manifests,
        client_sha1: text("client_sha1"),
    }
}

/// The version Horizon plays.
pub fn version() -> String {
    pins().version
}

/// The prepared resources in the game folder `game_dir`; on the PS Vita, outside it
/// ([`horizon_threads::vita_resources_dir`]: the console can't reach folders as deep).
pub fn resources_dir(game_dir: &Path) -> PathBuf {
    #[cfg(target_os = "vita")]
    {
        let _ = game_dir;
        horizon_threads::vita_resources_dir()
    }
    #[cfg(not(target_os = "vita"))]
    game_dir.join(".local/horizon-client").join(pins().version)
}

/// Whether a download already put the version's files here (its asset list and sounds).
pub fn downloaded(game_dir: &Path) -> bool {
    let resources = resources_dir(game_dir);
    resources.join("asset-index.json").is_file()
        && resources.join("assets/minecraft/sounds.json").is_file()
        && resources.join("pack.png").is_file()
}

/// Whether the files only a computer can make (horizon-prepare's Java exporters) are missing.
pub fn missing_from_computer(game_dir: &Path) -> bool {
    let resources = resources_dir(game_dir);
    !["horizon-resources.json", "facts.json"]
        .iter()
        .all(|name| resources.join(name).is_file())
}

/// What a run does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Job {
    /// Mojang's files, then the computer's when they're missing.
    Everything,
    /// Only the computer's.
    FromComputer,
    /// Everything from the computer, Mojang's files too (the copy horizon-prepare made there):
    /// no download from Mojang.
    AllFromComputer,
}

/// The run a press starts in `game_dir`: everything until Mojang's files are here, then the
/// computer's while they're missing, and a check of everything once all is there.
pub fn job_for(game_dir: &Path) -> Job {
    if downloaded(game_dir) && missing_from_computer(game_dir) {
        Job::FromComputer
    } else {
        Job::Everything
    }
}

/// Starts `job` into the game folder `game_dir` on a thread of its own; does nothing while one
/// runs.
pub fn start(game_dir: PathBuf, job: Job) {
    if RUNNING.swap(true, Relaxed) {
        return;
    }
    CANCEL.store(false, Relaxed);
    set(State::Running {
        stage: Stage::Version,
        done: 0,
        total: 0,
        bytes: false,
        item: String::new(),
    });
    let spawned = std::thread::Builder::new()
        .name("Game files".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let http = Http::new();
            let result = match job {
                Job::Everything => download(&game_dir, &http).and_then(|()| {
                    if missing_from_computer(&game_dir) {
                        from_computer(&game_dir, &http, false)
                    } else {
                        Ok(())
                    }
                }),
                Job::FromComputer => from_computer(&game_dir, &http, false),
                Job::AllFromComputer => from_computer(&game_dir, &http, true),
            };
            let end = match result {
                Ok(()) => State::Done,
                Err(_) if CANCEL.load(Relaxed) => State::Cancelled,
                Err(message) => State::Failed(message),
            };
            match &end {
                State::Failed(message) => {
                    log::warn!("Horizon: game files download failed: {message}");
                    horizon_threads::startup_trace(&format!("game files failed: {message}"));
                }
                other => {
                    log::info!("Horizon: game files download ended: {other:?}");
                    horizon_threads::startup_trace(&format!("game files ended: {other:?}"));
                }
            }
            set(end);
            RUNNING.store(false, Relaxed);
        });
    if spawned.is_err() {
        set(State::Failed(crate::lang::get(
            "Horizon couldn't start the download.",
        )));
        RUNNING.store(false, Relaxed);
    }
}

/// Where downloads come from: Mojang's servers, or a test's files.
trait Source: Sync {
    /// The body at `url`, read a piece at a time into `sink`.
    fn get(
        &self,
        url: &str,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String>;

    /// The body at `url` from byte `from` on, into `sink`; false, with nothing sent, when the
    /// source can't start there (it then has to be fetched from the start).
    fn get_from(
        &self,
        url: &str,
        from: u64,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<bool, String> {
        let _ = (url, from, sink);
        Ok(false)
    }

    /// The answer to `body` posted to `url`, read a piece at a time into `sink`.
    fn post(
        &self,
        url: &str,
        body: &[u8],
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        let _ = (body, sink);
        Err(format!("{url}: no POST here"))
    }
}

struct Http(ureq::Agent);

impl Http {
    fn new() -> Self {
        // No limit on a whole request (the jar takes minutes on the console's Wi-Fi), only on
        // connecting and on each read: a read that waits longer is a stalled connection, which
        // `download_checked` opens again where it stopped.
        Self(
            ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(20))
                .timeout_read(Duration::from_secs(20))
                .user_agent(&format!("Horizon/{}", horizon_core::release::VERSION))
                .build(),
        )
    }
}

impl Http {
    /// Mojang's servers, or the player's computer on the home network.
    fn who(url: &str) -> String {
        if url.starts_with("https://") {
            crate::lang::get("Mojang's servers")
        } else {
            crate::lang::get("your computer")
        }
    }

    fn unreachable(url: &str, detail: String) -> String {
        format!(
            "{} ({detail})",
            crate::lang::tr("Could not reach %s.", &[&Self::who(url)])
        )
    }

    /// A request's answer, or why there is none.
    fn answer(
        url: &str,
        answer: Result<ureq::Response, ureq::Error>,
    ) -> Result<ureq::Response, String> {
        match answer {
            Ok(r) => Ok(r),
            Err(ureq::Error::Status(status, _)) => Err(crate::lang::tr(
                "%s answered %s.",
                &[&Self::who(url), &status],
            )),
            Err(ureq::Error::Transport(transport)) => {
                Err(Self::unreachable(url, transport.to_string()))
            }
        }
    }

    /// `response`'s body, a piece at a time into `sink`.
    fn stream(
        url: &str,
        response: ureq::Response,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut reader = response.into_reader();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            if CANCEL.load(Relaxed) {
                return Err("cancelled".into());
            }
            let n = reader
                .read(&mut buffer)
                .map_err(|e| Self::unreachable(url, e.to_string()))?;
            if n == 0 {
                return Ok(());
            }
            sink(&buffer[..n])?;
        }
    }
}

impl Source for Http {
    fn get(
        &self,
        url: &str,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        let response = Self::answer(url, self.0.get(url).call())?;
        Self::stream(url, response, sink)
    }

    fn post(
        &self,
        url: &str,
        body: &[u8],
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        let response = Self::answer(url, self.0.post(url).send_bytes(body))?;
        Self::stream(url, response, sink)
    }

    fn get_from(
        &self,
        url: &str,
        from: u64,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<bool, String> {
        let request = self.0.get(url).set("Range", &format!("bytes={from}-"));
        let response = match request.call() {
            // Only "Partial Content" starts where asked; a whole body (200) would start over.
            Ok(r) if r.status() == 206 => r,
            Ok(_) | Err(ureq::Error::Status(416, _)) => return Ok(false),
            Err(ureq::Error::Status(status, _)) => {
                return Err(crate::lang::tr(
                    "%s answered %s.",
                    &[&Self::who(url), &status],
                ));
            }
            Err(ureq::Error::Transport(transport)) => {
                return Err(Self::unreachable(url, transport.to_string()));
            }
        };
        Self::stream(url, response, sink).map(|()| true)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

/// The whole body at `url`, checked against `sha1`.
fn fetch(source: &dyn Source, url: &str, sha1: &str, name: &str) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    source.get(url, &mut |piece| {
        body.extend_from_slice(piece);
        Ok(())
    })?;
    if hex(&Sha1::digest(&body)) != sha1 {
        return Err(mismatch(name));
    }
    Ok(body)
}

fn mismatch(name: &str) -> String {
    crate::lang::tr("%s isn't the file Horizon expects. Try again.", &[&name])
}

/// A file's expected digest: Mojang lists SHA-1s, the sender SHA-256s.
#[derive(Clone, Copy)]
enum Expect<'a> {
    Sha1(&'a str),
    Sha256(&'a str),
}

impl<'a> Expect<'a> {
    fn hasher(self) -> Box<dyn sha2::digest::DynDigest> {
        match self {
            Expect::Sha1(_) => Box::new(Sha1::new()),
            Expect::Sha256(_) => Box::new(Sha256::new()),
        }
    }

    fn wanted(self) -> &'a str {
        match self {
            Expect::Sha1(h) | Expect::Sha256(h) => h,
        }
    }
}

/// Downloads `url` into `path` through `path.partial`, checked against `sha1`, telling
/// `progress` each piece's length; the file appears only whole and right.
fn download_file(
    source: &dyn Source,
    url: &str,
    path: &Path,
    sha1: &str,
    name: &str,
    progress: &dyn Fn(u64),
) -> Result<(), String> {
    download_checked(source, url, path, Expect::Sha1(sha1), name, progress)
}

/// How many tries in a row may end without a new byte before a download gives up.
const STALLS: u32 = 4;
/// The pause before a stalled download is opened again.
const STALL_PAUSE: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(2)
};

/// Downloads `url` into `path` through `path.partial`, checked against `expect`. A connection
/// that stalls or drops is opened again from the byte it reached (a ranged request), and a
/// partial file an earlier run left is continued, not fetched again: on the console's Wi-Fi a
/// 41 MB jar may stall more than once. Only a file found whole and right takes `path`'s name; a
/// wrong one is deleted.
fn download_checked(
    source: &dyn Source,
    url: &str,
    path: &Path,
    expect: Expect<'_>,
    name: &str,
    progress: &dyn Fn(u64),
) -> Result<(), String> {
    let partial = path.with_file_name(format!(
        "{}.partial",
        path.file_name().unwrap().to_string_lossy()
    ));
    let mut hash = expect.hasher();
    // What an earlier run left, hashed again (its bytes count as done).
    let mut have = 0u64;
    if let Ok(mut old) = fs::File::open(&partial) {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let n = old.read(&mut buffer).map_err(io(&partial))?;
            if n == 0 {
                break;
            }
            stopped()?;
            hash.update(&buffer[..n]);
            have += n as u64;
            progress(n as u64);
        }
    }
    let resumed = have > 0;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&partial)
        .map_err(io(&partial))?;
    let mut stalls = 0;
    loop {
        let before = have;
        let mut wrote = Ok(());
        let mut sink = |piece: &[u8]| {
            if let Err(e) = file.write_all(piece) {
                wrote = Err(io(&partial)(e));
                return Err("write".to_owned());
            }
            hash.update(piece);
            have += piece.len() as u64;
            progress(piece.len() as u64);
            Ok(())
        };
        let result = if before == 0 {
            source.get(url, &mut sink)
        } else {
            match source.get_from(url, before, &mut sink) {
                Ok(true) => Ok(()),
                Ok(false) => {
                    // The source can't start there: from the start, once.
                    drop(file);
                    let _ = fs::remove_file(&partial);
                    return download_checked(source, url, path, expect, name, progress);
                }
                Err(e) => Err(e),
            }
        };
        wrote?;
        match result {
            Ok(()) => break,
            Err(e) => {
                stopped()?;
                stalls = if have > before { 1 } else { stalls + 1 };
                let mb = |n: u64| n as f64 / 1e6;
                horizon_threads::startup_trace(&format!(
                    "game files: {name} stopped at {:.1} MB ({e}); try {stalls} of {STALLS}",
                    mb(have)
                ));
                if stalls >= STALLS {
                    // What arrived stays for the next try.
                    return Err(e);
                }
                let mut waited = Duration::ZERO;
                while waited < STALL_PAUSE {
                    stopped()?;
                    std::thread::sleep(Duration::from_millis(100));
                    waited += Duration::from_millis(100);
                }
            }
        }
    }
    drop(file);
    if hex(&hash.finalize()) != expect.wanted() {
        let _ = fs::remove_file(&partial);
        if resumed {
            // What an earlier run left was another file, or damaged: from the start, once.
            return download_checked(source, url, path, expect, name, progress);
        }
        return Err(mismatch(name));
    }
    // FAT can't rename over a file.
    let _ = fs::remove_file(path);
    fs::rename(&partial, path).map_err(io(path))
}

fn sha1_of(path: &Path, progress: &dyn Fn(u64)) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut hash = Sha1::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).ok()?;
        if n == 0 {
            return Some(hex(&hash.finalize()));
        }
        if CANCEL.load(Relaxed) {
            return None;
        }
        hash.update(&buffer[..n]);
        progress(n as u64);
    }
}

/// `name` (a jar member's or an asset's) as a path below its folder; none for one that would
/// leave it.
fn relative(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    path.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| path.to_path_buf())
}

/// The assets the game plays that only the asset index holds, as horizon-prepare imports them
/// (sounds.rs `KINDS`): sounds, the full panorama, fonts, the built-in packs and languages.
fn wanted_asset(name: &str) -> bool {
    name == "minecraft/sounds.json"
        || name.starts_with("minecraft/sounds/")
        || overrides_jar(name)
        || name.starts_with("minecraft/resourcepacks/")
}

/// Indexed assets that take the place of the jar's member of the same name (its 1x1 panorama
/// placeholders, its empty unifont list, its lone language).
fn overrides_jar(name: &str) -> bool {
    (name.starts_with("minecraft/textures/gui/title/background/panorama_")
        && name.ends_with(".png"))
        || name.starts_with("minecraft/font/")
        || name == "pack.mcmeta"
        || name.starts_with("minecraft/lang/")
}

fn report(stage: Stage, done: u64, total: u64, bytes: bool, item: &str) {
    set(State::Running {
        stage,
        done,
        total,
        bytes,
        item: item.to_owned(),
    });
}

fn stopped() -> Result<(), String> {
    if CANCEL.load(Relaxed) {
        Err("cancelled".into())
    } else {
        Ok(())
    }
}

fn download(game_dir: &Path, source: &dyn Source) -> Result<(), String> {
    let pins = pins();
    let v = &pins.version;
    let store = game_dir.join(".local/minecraft/versions").join(v);
    let resources = resources_dir(game_dir);
    make_folder(&store)?;
    make_folder(&resources)?;

    // The version file, unless one Horizon accepts is here.
    report(Stage::Version, 0, 1, false, &format!("{v}.json"));
    let manifest_path = store.join(format!("{v}.json"));
    let kept = fs::read(&manifest_path)
        .ok()
        .filter(|b| pins.manifests.contains(&hex(&Sha1::digest(b))));
    let manifest = match kept {
        Some(bytes) => bytes,
        None => {
            let sha1 = &pins.manifests[0];
            let url = format!("https://piston-meta.mojang.com/v1/packages/{sha1}/{v}.json");
            let body = fetch(source, &url, sha1, &format!("{v}.json"))?;
            fs::write(&manifest_path, &body).map_err(io(&manifest_path))?;
            body
        }
    };
    let manifest: Value = serde_json::from_slice(&manifest).map_err(|e| e.to_string())?;
    let text = |v: &Value, key: &str| {
        v[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("The version file has no {key}"))
    };
    stopped()?;

    // The client jar, unless it is here whole.
    let client = &manifest["downloads"]["client"];
    let jar = store.join(format!("{v}.jar"));
    let size = client["size"].as_u64().unwrap_or(0);
    let counted = AtomicU64::new(0);
    let done = &counted;
    let jar_name = format!("{v}.jar");
    let advance = |stage: Stage, total: u64, item: &str| {
        let item = item.to_owned();
        move |n: u64| {
            let now = done.fetch_add(n, Relaxed) + n;
            report(stage, now, total, true, &item);
        }
    };
    let whole = fs::metadata(&jar).is_ok_and(|m| m.len() == size)
        && sha1_of(&jar, &advance(Stage::Game, size, &jar_name)).as_deref()
            == Some(pins.client_sha1.as_str());
    stopped()?;
    if !whole {
        done.store(0, Relaxed);
        download_file(
            source,
            &text(client, "url")?,
            &jar,
            &pins.client_sha1,
            &jar_name,
            &advance(Stage::Game, size, &jar_name),
        )?;
    }

    // The asset index, unless the one the version file names is here.
    let index = &manifest["assetIndex"];
    let index_sha1 = text(index, "sha1")?;
    report(Stage::Index, 0, 1, false, "asset-index.json");
    let index_path = resources.join("asset-index.json");
    let index_bytes = match fs::read(&index_path) {
        Ok(bytes) if hex(&Sha1::digest(&bytes)) == index_sha1 => bytes,
        _ => {
            let body = fetch(
                source,
                &text(index, "url")?,
                &index_sha1,
                "asset-index.json",
            )?;
            fs::write(&index_path, &body).map_err(io(&index_path))?;
            body
        }
    };
    let index: Value = serde_json::from_slice(&index_bytes).map_err(|e| e.to_string())?;
    let objects: Vec<(String, String, u64)> = index["objects"]
        .as_object()
        .ok_or("The asset index has no objects")?
        .iter()
        .filter(|(name, _)| wanted_asset(name))
        .filter_map(|(name, info)| {
            Some((
                name.clone(),
                info["hash"].as_str()?.to_owned(),
                info["size"].as_u64()?,
            ))
        })
        .collect();
    stopped()?;

    unpack(&jar, &resources, &objects)?;
    assets(source, &resources, &objects)
}

/// Writes the jar's `assets/`, `data/` and `pack.png` into `resources`, but for the members an
/// indexed asset takes the place of; a file already holding the member (its size and CRC) is
/// kept.
fn unpack(jar: &Path, resources: &Path, objects: &[(String, String, u64)]) -> Result<(), String> {
    let replaced: HashSet<String> = objects
        .iter()
        .filter(|(name, ..)| overrides_jar(name))
        .map(|(name, ..)| format!("assets/{name}"))
        .collect();
    let file = fs::File::open(jar).map_err(io(jar))?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|e| format!("{}: {e}", jar.display()))?;
    let members: Vec<usize> = (0..zip.len())
        .filter(|&i| {
            zip.name_for_index(i)
                .and_then(Result::ok)
                .is_some_and(|name| {
                    (name.starts_with("assets/") || name.starts_with("data/") || name == "pack.png")
                        && !name.ends_with('/')
                        && !replaced.contains(name.as_ref())
                })
        })
        .collect();
    let total = members.len() as u64;
    let mut made: HashSet<PathBuf> = HashSet::new();
    let mut bytes = Vec::new();
    for (n, &i) in members.iter().enumerate() {
        stopped()?;
        let mut member = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = member.name().map_err(|e| e.to_string())?.into_owned();
        if n % 16 == 0 {
            report(Stage::Unpack, n as u64, total, false, &name);
        }
        let target =
            resources.join(relative(&name).ok_or_else(|| format!("Bad jar member {name}"))?);
        if out_of_reach(&target) {
            continue;
        }
        let (size, crc) = (member.size(), member.crc32());
        if fs::metadata(&target).is_ok_and(|m| m.len() == size) {
            if let Ok(existing) = fs::read(&target)
                && crc32fast::hash(&existing) == crc
            {
                continue;
            }
        }
        bytes.clear();
        member
            .read_to_end(&mut bytes)
            .map_err(|e| format!("{name}: {e}"))?;
        let parent = target.parent().unwrap();
        if !made.contains(parent) {
            make_folder(parent)?;
            made.insert(parent.to_path_buf());
        }
        fs::write(&target, &bytes).map_err(io(&target))?;
    }
    report(Stage::Unpack, total, total, false, "");
    Ok(())
}

/// Downloads the wanted assets that aren't here at their size, `JOBS` at a time. One that
/// fails after three tries doesn't stop the others; the download then fails, naming how many.
fn assets(
    source: &dyn Source,
    resources: &Path,
    objects: &[(String, String, u64)],
) -> Result<(), String> {
    let assets = resources.join("assets");
    let mut missing = Vec::new();
    for (n, (name, hash, size)) in objects.iter().enumerate() {
        if n % 64 == 0 {
            stopped()?;
            report(Stage::Check, n as u64, objects.len() as u64, false, name);
        }
        let path = assets.join(relative(name).ok_or_else(|| format!("Bad asset name {name}"))?);
        if !fs::metadata(&path).is_ok_and(|m| m.len() == *size) {
            missing.push((name.as_str(), hash.as_str(), *size, path));
        }
    }
    let total: u64 = missing.iter().map(|(_, _, size, _)| size).sum();
    let done = AtomicU64::new(0);
    let next = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let current = Arc::new(Mutex::new(String::new()));
    report(Stage::Assets, 0, total, true, "");
    let made = Mutex::new(HashSet::<PathBuf>::new());
    std::thread::scope(|scope| {
        for _ in 0..JOBS {
            let builder = std::thread::Builder::new()
                .name("Game files".into())
                .stack_size(512 * 1024);
            let worker = || {
                loop {
                    if CANCEL.load(Relaxed) {
                        return;
                    }
                    let Some((name, hash, _, path)) = missing.get(next.fetch_add(1, Relaxed))
                    else {
                        return;
                    };
                    *current.lock().unwrap() = name.to_string();
                    let parent = path.parent().unwrap();
                    if !made.lock().unwrap().contains(parent) {
                        let _ = make_folder(parent);
                        made.lock().unwrap().insert(parent.to_path_buf());
                    }
                    let url = format!("{OBJECTS}/{}/{hash}", &hash[..2]);
                    let mut ok = false;
                    for _ in 0..3 {
                        let got = AtomicU64::new(0);
                        let result = download_file(source, &url, path, hash, name, &|n| {
                            got.fetch_add(n, Relaxed);
                            let now = done.fetch_add(n, Relaxed) + n;
                            report(Stage::Assets, now, total, true, &current.lock().unwrap());
                        });
                        if result.is_ok() {
                            ok = true;
                            break;
                        }
                        // A try that failed half way gives back what it counted.
                        done.fetch_sub(got.load(Relaxed), Relaxed);
                        if CANCEL.load(Relaxed) {
                            return;
                        }
                        if let Err(e) = result {
                            log::warn!("Horizon: asset {name}: {e}");
                        }
                    }
                    if !ok {
                        failed.fetch_add(1, Relaxed);
                    }
                }
            };
            if builder.spawn_scoped(scope, worker).is_err() {
                failed.fetch_add(1, Relaxed);
            }
        }
    });
    stopped()?;
    match failed.load(Relaxed) {
        0 => Ok(()),
        n => Err(crate::lang::tr(
            "%s files couldn't be downloaded. Try again to fetch the rest.",
            &[&n],
        )),
    }
}

/// A sender found on the network: where to ask, and its game version.
struct Sender {
    base: String,
    version: String,
}

/// Reads one sender's answer (`HORIZON-SEND 1 <port> <version>`) sent from `from`.
fn announcement(text: &str, from: std::net::IpAddr) -> Option<Sender> {
    let mut parts = text.split(' ');
    if (parts.next()?, parts.next()?) != ("HORIZON-SEND", "1") {
        return None;
    }
    let port: u16 = parts.next()?.parse().ok()?;
    Some(Sender {
        base: format!("http://{from}:{port}{SEND_PREFIX}"),
        version: parts.next()?.trim().to_owned(),
    })
}

/// Finds a sender sending this version: asks `ask` (everyone's address on the network, port
/// [`DISCOVERY_PORT`]) once a second, `HORIZON-FIND 1 <version>`, from a port of the moment,
/// until one answers or the run is cancelled. The PS Vita refuses a program a fixed port to
/// listen on ("Permission denied" binding UDP 47731, 2026-12-10), while answers to its own
/// questions reach it, as DNS answers do. One for another version is said in the view and
/// passed over.
fn find_sender(version: &str, ask: std::net::SocketAddr) -> Result<Sender, String> {
    report(Stage::Searching, 0, 0, false, "");
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).map_err(|e| format!("UDP: {e}"))?;
    if let Err(e) = socket.set_broadcast(true) {
        horizon_threads::startup_trace(&format!("game files: UDP broadcast refused: {e}"));
    }
    // A timeout lets Cancel through; where the network library has none, it is polled.
    if socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .is_err()
    {
        socket.set_nonblocking(true).map_err(|e| e.to_string())?;
    }
    let question = format!("HORIZON-FIND 1 {version}");
    let mut asked: Option<std::time::Instant> = None;
    let mut said = false;
    let mut buffer = [0u8; 512];
    loop {
        stopped()?;
        if asked.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
            asked = Some(std::time::Instant::now());
            if let Err(e) = socket.send_to(question.as_bytes(), ask)
                && !said
            {
                // Once: the next question may pass (Wi-Fi joining).
                said = true;
                horizon_threads::startup_trace(&format!("game files: asking {ask}: {e}"));
            }
        }
        match socket.recv_from(&mut buffer) {
            Ok((n, from)) => {
                let text = String::from_utf8_lossy(&buffer[..n]);
                let Some(sender) = announcement(&text, from.ip()) else {
                    continue;
                };
                if sender.version == version {
                    log::info!("Horizon: game files from {}", sender.base);
                    horizon_threads::startup_trace(&format!(
                        "game files: sender at {}",
                        sender.base
                    ));
                    return Ok(sender);
                }
                report(
                    Stage::Searching,
                    0,
                    0,
                    false,
                    &crate::lang::tr(
                        "The computer at %s sends Minecraft %s: this PS Vita needs %s.",
                        &[&from.ip(), &sender.version, &version],
                    ),
                );
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("UDP: {e}")),
        }
    }
}

/// One file the sender sends.
struct Sent {
    path: PathBuf,
    name: String,
    size: u64,
    sha256: String,
}

/// Whether a prepared folder's file is Mojang's own (from the jar or the asset index), which
/// the console can download from Mojang instead of taking it from the computer.
fn mojangs(name: &str) -> bool {
    matches!(
        name.split('/').next().unwrap_or(""),
        "assets" | "data" | "pack.png" | "asset-index.json"
    )
}

/// The files the sender at `base` lists, checked to stay inside the prepared folder; Mojang's
/// own only with `mojang` (else they come from Mojang's download, and are left out).
fn sent_files(
    source: &dyn Source,
    base: &str,
    resources: &Path,
    mojang: bool,
) -> Result<Vec<Sent>, String> {
    let mut body = Vec::new();
    source.get(&format!("{base}files"), &mut |piece| {
        body.extend_from_slice(piece);
        Ok(())
    })?;
    let index: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    index["files"]
        .as_array()
        .ok_or("Your computer sent no list of files")?
        .iter()
        .filter(|f| mojang || !f["path"].as_str().is_some_and(mojangs))
        .map(|f| {
            let name = f["path"].as_str().ok_or("A file without a name")?;
            let path = relative(name)
                .filter(|_| name != "horizon-data.bin")
                .ok_or_else(|| format!("Your computer sent a file Horizon won't write: {name}"))?;
            Ok(Sent {
                path: resources.join(path),
                name: name.to_owned(),
                size: f["size"].as_u64().ok_or("A file without a size")?,
                sha256: f["sha256"]
                    .as_str()
                    .ok_or("A file without a SHA-256")?
                    .to_owned(),
            })
        })
        .collect()
}

fn sha256_of(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).ok()?;
        if n == 0 {
            return Some(hex(&hash.finalize()));
        }
        hash.update(&buffer[..n]);
    }
}

/// Takes the files only a computer makes from Horizon Vita Sender on the home network, and with
/// `mojang` Mojang's own as well.
fn from_computer(game_dir: &Path, source: &dyn Source, mojang: bool) -> Result<(), String> {
    let pins = pins();
    let everyone = std::net::SocketAddr::from(([255, 255, 255, 255], DISCOVERY_PORT));
    let sender = find_sender(&pins.version, everyone)?;
    receive(source, &sender.base, &resources_dir(game_dir), mojang)
}

/// Files asked for in one request: thousands of small ones otherwise cost a request each.
const BATCH_FILES: usize = 512;
const BATCH_BYTES: u64 = 8 << 20;

/// A folder's files, read in one go: names to size and last change. The console finds a path
/// by reading its folder, entry by entry, so looking up each of 27,000 files on its own took
/// most of the 17 minutes a first check took on the console (2026-12-15); one read of each
/// folder gives the same in seconds.
type Folder = HashMap<std::ffi::OsString, (u64, u128)>;

/// The files of `dir`, or `None` where it can't be read (missing, or refused by the console).
#[cfg(not(target_os = "vita"))]
fn read_folder(dir: &Path) -> Option<Folder> {
    let mut out = Folder::new();
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() {
            let changed = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            out.insert(entry.file_name(), (meta.len(), changed));
        }
    }
    Some(out)
}

/// The files of `dir`, or `None` where it can't be read (missing, or refused by the console).
#[cfg(target_os = "vita")]
fn read_folder(dir: &Path) -> Option<Folder> {
    let files = horizon_threads::vita_folder::files(dir)?;
    Some(
        files
            .into_iter()
            .map(|(name, size, changed)| (name, (size, changed)))
            .collect(),
    )
}

/// The folders read so far, each once, and whether the console opens their files.
#[derive(Default)]
struct Folders(HashMap<PathBuf, Option<(Folder, Option<bool>)>>);

impl Folders {
    /// The size and last change of the file at `path`, if its folder lists it and the console
    /// opens it. The console lists folders whose files it then refuses (`Invalid argument`,
    /// folders a computer copied onto the card, 2026-12-08), so the first file of each folder
    /// is also looked up by its path.
    fn file(&mut self, path: &Path) -> Option<(u64, u128)> {
        let dir = path.parent()?;
        let (folder, opens) = self
            .0
            .entry(dir.to_path_buf())
            .or_insert_with(|| read_folder(dir).map(|folder| (folder, None)))
            .as_mut()?;
        let found = folder.get(path.file_name()?).copied()?;
        opens
            .get_or_insert_with(|| fs::metadata(path).is_ok())
            .then_some(found)
    }
}

/// The console's record of the computer's files it has checked: for each, its SHA-256 and the
/// size and last change it had then. A file listed with the same three is whole without reading
/// it again (the 248 MB of them took minutes to hash on the console).
const RECORD: &str = ".horizon-received";

fn read_record(resources: &Path) -> HashMap<String, (String, u64, u128)> {
    let text = fs::read_to_string(resources.join(RECORD)).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, ' ');
            let sha256 = parts.next()?.to_owned();
            let size = parts.next()?.parse().ok()?;
            let changed = parts.next()?.parse().ok()?;
            Some((parts.next()?.to_owned(), (sha256, size, changed)))
        })
        .collect()
}

/// Writes the record of `whole`, each as its folder lists it now. Only the computer's own files
/// go in: Mojang's count as whole by their size alone.
fn write_record(resources: &Path, whole: &[&Sent]) {
    let mut folders = Folders::default();
    let mut text = String::new();
    for file in whole.iter().filter(|f| !mojangs(&f.name)) {
        if let Some((size, changed)) = folders.file(&file.path)
            && size == file.size
        {
            text.push_str(&format!("{} {size} {changed} {}\n", file.sha256, file.name));
        }
    }
    let _ = fs::write(resources.join(RECORD), text);
}

/// The deepest level below the memory card's root (`ux0:`) at which the PS Vita makes or opens a
/// folder: one level deeper it answers `Invalid argument` (VitaShell: 0x80010016, 2026-12-15).
const VITA_DEEPEST_FOLDER: usize = 10;

/// Whether the PS Vita can't hold the file at `path`: its folder is deeper than
/// [`VITA_DEEPEST_FOLDER`]. In `ux0:horizon-mc-data` every game file fits (the deepest folder is
/// at level 10); this keeps a transfer going if a later version goes deeper, leaving those files
/// out. Elsewhere every file fits.
fn out_of_reach(path: &Path) -> bool {
    cfg!(target_os = "vita")
        && path.parent().is_some_and(|dir| {
            let dir = dir.to_string_lossy();
            let below_root = dir.split_once(':').map_or(&*dir, |(_, rest)| rest);
            below_root
                .split('/')
                .filter(|part| !part.is_empty() && *part != ".")
                .count()
                > VITA_DEEPEST_FOLDER
        })
}

/// Makes the folder `dir` and every missing folder above it, from the top. The console answers
/// `Invalid argument`, not `NotFound`, when a folder's parent is missing (2026-12-15: the
/// transfer stopped on each folder whose parent had been deleted), so `fs::create_dir_all`, which
/// makes the parents only on `NotFound`, gives up there. A folder the console still refuses is
/// deleted and made again, its files sent again.
fn make_folder(dir: &Path) -> Result<(), String> {
    let mut missing = Vec::new();
    let mut at = dir;
    while !at.is_dir() {
        missing.push(at);
        match at.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => at = parent,
            _ => break,
        }
    }
    for folder in missing.into_iter().rev() {
        let Err(first) = fs::create_dir(folder) else {
            continue;
        };
        if folder.is_dir() {
            continue;
        }
        horizon_threads::startup_trace(&format!(
            "game files: the console refused the folder {} ({first}); making it again",
            folder.display()
        ));
        let _ = fs::remove_file(folder);
        let _ = fs::remove_dir_all(folder);
        fs::create_dir(folder).map_err(|e| {
            format!(
                "{}: {e}. The PS Vita can't use this folder: delete it from the memory card on a \
                 computer, then try again.",
                folder.display()
            )
        })?;
    }
    Ok(())
}

/// Creates the file at `path`, deleting first one the console refuses (as [`make_folder`]).
fn create_file(path: &Path) -> Result<fs::File, String> {
    fs::File::create(path).or_else(|first| {
        horizon_threads::startup_trace(&format!(
            "game files: the console refused the file {} ({first}); writing it again",
            path.display()
        ));
        let _ = fs::remove_file(path);
        fs::File::create(path).map_err(io(path))
    })
}

/// Takes from the sender at `base` each listed file `resources` doesn't hold, in batches,
/// `horizon-resources.json` last, then tells it the console has them all. A file counts as here
/// by its size and SHA-256 (Mojang's own by their size, as their download keeps them; the
/// computer's by the record when it changed in nothing since).
fn receive(source: &dyn Source, base: &str, resources: &Path, mojang: bool) -> Result<(), String> {
    report(Stage::Compare, 0, 0, false, "");
    let mut files = sent_files(source, base, resources, mojang)?;
    let listed = files.len();
    files.retain(|file| !out_of_reach(&file.path));
    if files.len() < listed {
        horizon_threads::startup_trace(&format!(
            "game files: {} files left out, in folders too deep for the console",
            listed - files.len()
        ));
    }
    let total_files = files.len() as u64;
    let record = read_record(resources);
    let mut folders = Folders::default();
    let started = std::time::Instant::now();
    let (mut hashed, mut hashed_bytes) = (0, 0);
    let mut wanted = Vec::new();
    let mut whole = Vec::new();
    for (n, file) in files.iter().enumerate() {
        stopped()?;
        if n % 64 == 0 {
            report(Stage::Compare, n as u64, total_files, false, &file.name);
        }
        let here = folders.file(&file.path);
        let is_whole = here.is_some_and(|(size, changed)| {
            size == file.size
                && (mojangs(&file.name)
                    || record.get(&file.name)
                        == Some(&(file.sha256.clone(), size, changed))
                    || {
                        hashed += 1;
                        hashed_bytes += size;
                        sha256_of(&file.path).as_deref() == Some(file.sha256.as_str())
                    })
        });
        if is_whole {
            whole.push(file);
        } else {
            wanted.push(file);
        }
    }
    horizon_threads::startup_trace(&format!(
        "game files: checked {total_files} files in {} folders in {:.1} s ({hashed} read whole, \
         {:.1} MB); {} to take",
        folders.0.len(),
        started.elapsed().as_secs_f32(),
        hashed_bytes as f64 / 1e6,
        wanted.len()
    ));
    if hashed > 0 {
        write_record(resources, &whole);
    }
    let result = take_wanted(source, base, resources, wanted, &mut whole);
    write_record(resources, &whole);
    result?;
    report(Stage::Receive, 1, 1, true, "");
    // Tells the sender this console has everything; it does even if the sender can't hear it.
    let _ = source.get(&format!("{base}done"), &mut |_| Ok(()));
    Ok(())
}

/// Takes `wanted` from the sender, adding each file to `whole` once it is.
fn take_wanted<'a>(
    source: &dyn Source,
    base: &str,
    resources: &Path,
    mut wanted: Vec<&'a Sent>,
    whole: &mut Vec<&'a Sent>,
) -> Result<(), String> {
    // The game's sign that the folder is whole goes first and comes back last.
    let manifest = resources.join("horizon-resources.json");
    let last = wanted
        .iter()
        .position(|f| f.path == manifest)
        .map(|at| wanted.remove(at));
    if last.is_some() {
        let _ = fs::remove_file(&manifest);
    }
    let total: u64 = wanted.iter().map(|f| f.size).sum::<u64>() + last.map_or(0, |f| f.size);
    report(Stage::Receive, 0, total, true, "");
    let done = AtomicU64::new(0);
    let mut made: HashSet<PathBuf> = HashSet::new();
    for file in &wanted {
        let parent = file.path.parent().unwrap();
        if made.insert(parent.to_path_buf()) {
            make_folder(parent)?;
        }
    }
    let mut left = &wanted[..];
    let mut stalls = 0;
    while !left.is_empty() {
        stopped()?;
        let mut count = 0;
        let mut bytes = 0;
        while count < left.len()
            && count < BATCH_FILES
            && (count == 0 || bytes + left[count].size <= BATCH_BYTES)
        {
            bytes += left[count].size;
            count += 1;
        }
        let batch = &left[..count];
        let (finished, result) = take_batch(source, base, batch, &|n, name| {
            let now = done.fetch_add(n, Relaxed) + n;
            report(Stage::Receive, now, total, true, name);
        });
        whole.extend_from_slice(&batch[..finished]);
        left = &left[finished..];
        match result {
            Ok(()) => stalls = 0,
            Err(e) => {
                stopped()?;
                stalls = if finished > 0 { 1 } else { stalls + 1 };
                horizon_threads::startup_trace(&format!(
                    "game files: a batch from the computer stopped after {finished} of {} files \
                     ({e}); try {stalls} of {STALLS}",
                    batch.len()
                ));
                if stalls >= STALLS {
                    return Err(e);
                }
                std::thread::sleep(STALL_PAUSE);
            }
        }
    }
    if let Some(file) = last {
        download_checked(
            source,
            &format!("{base}file/{}", file.name),
            &file.path,
            Expect::Sha256(&file.sha256),
            &file.name,
            &|n| {
                let now = done.fetch_add(n, Relaxed) + n;
                report(Stage::Receive, now, total, true, &file.name);
            },
        )?;
        whole.push(file);
    }
    Ok(())
}

/// Asks the sender at `base` for `batch` in one request (`POST batch`, the paths a line each;
/// the answer is their bytes one after the other) and writes each file as it comes, checked
/// against its SHA-256. Returns how many files were written whole and right, and how the
/// request ended; a file cut off is deleted.
fn take_batch(
    source: &dyn Source,
    base: &str,
    batch: &[&Sent],
    progress: &dyn Fn(u64, &str),
) -> (usize, Result<(), String>) {
    let names: Vec<&str> = batch.iter().map(|f| f.name.as_str()).collect();
    let mut finished = 0;
    let mut open: Option<(fs::File, Sha256, u64)> = None;
    let mut failed = None;
    let result = source.post(
        &format!("{base}batch"),
        names.join("\n").as_bytes(),
        &mut |mut piece| {
            while !piece.is_empty() {
                let Some(file) = batch.get(finished) else {
                    return Err("Your computer sent more than it was asked for".into());
                };
                if open.is_none() {
                    let created = create_file(&file.path)?;
                    open = Some((created, Sha256::new(), 0));
                }
                let (out, hash, got) = open.as_mut().unwrap();
                let take = (file.size - *got).min(piece.len() as u64) as usize;
                out.write_all(&piece[..take]).map_err(io(&file.path))?;
                hash.update(&piece[..take]);
                *got += take as u64;
                piece = &piece[take..];
                progress(take as u64, &file.name);
                if *got == file.size {
                    let (_, hash, _) = open.take().unwrap();
                    if hex(&hash.finalize()) != file.sha256 {
                        let _ = fs::remove_file(&file.path);
                        failed = Some(mismatch(&file.name));
                        return Err("mismatch".into());
                    }
                    finished += 1;
                }
            }
            Ok(())
        },
    );
    // A file of nothing has no bytes to open it.
    while result.is_ok() && finished < batch.len() && batch[finished].size == 0 {
        let file = batch[finished];
        if let Err(e) = fs::write(&file.path, b"") {
            return (finished, Err(io(&file.path)(e)));
        }
        finished += 1;
    }
    if let Some((out, _, _)) = open.take() {
        drop(out);
        let _ = fs::remove_file(&batch[finished].path);
    }
    if let Some(e) = failed {
        return (finished, Err(e));
    }
    match result {
        Ok(()) if finished < batch.len() => (
            finished,
            Err(Http::unreachable(base, "the answer ended early".into())),
        ),
        other => (finished, other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Files served by URL, as Mojang's servers would.
    struct Served(HashMap<String, Vec<u8>>);

    impl Source for Served {
        fn get(
            &self,
            url: &str,
            sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
        ) -> Result<(), String> {
            let body = self.0.get(url).ok_or_else(|| format!("404 {url}"))?;
            for piece in body.chunks(7) {
                sink(piece)?;
            }
            Ok(())
        }

        fn get_from(
            &self,
            url: &str,
            from: u64,
            sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
        ) -> Result<bool, String> {
            let body = self.0.get(url).ok_or_else(|| format!("404 {url}"))?;
            for piece in body[from as usize..].chunks(7) {
                sink(piece)?;
            }
            Ok(true)
        }

        fn post(
            &self,
            url: &str,
            body: &[u8],
            sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
        ) -> Result<(), String> {
            let base = url
                .strip_suffix("batch")
                .ok_or_else(|| format!("404 {url}"))?;
            let mut answer = Vec::new();
            for name in std::str::from_utf8(body).unwrap().lines() {
                let file = self.0.get(&format!("{base}file/{name}"));
                answer.extend_from_slice(file.ok_or_else(|| format!("404 {name}"))?);
            }
            for piece in answer.chunks(7) {
                sink(piece)?;
            }
            Ok(())
        }
    }

    /// [`Served`] whose first batch is cut off after `cut` bytes.
    struct CutOnce {
        served: Served,
        cut: usize,
        cuts: AtomicUsize,
    }

    impl Source for CutOnce {
        fn get(
            &self,
            url: &str,
            sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
        ) -> Result<(), String> {
            self.served.get(url, sink)
        }

        fn post(
            &self,
            url: &str,
            body: &[u8],
            sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
        ) -> Result<(), String> {
            if self.cuts.fetch_add(1, Relaxed) > 0 {
                return self.served.post(url, body, sink);
            }
            let mut answer = Vec::new();
            self.served.post(url, body, &mut |piece| {
                answer.extend_from_slice(piece);
                Ok(())
            })?;
            sink(&answer[..self.cut])?;
            Err("timed out reading response".into())
        }
    }

    /// [`Served`] over a connection that stalls: each request stops after `per_try` bytes, and
    /// the offsets asked for are kept.
    struct Stalling {
        served: Served,
        per_try: usize,
        asked: Mutex<Vec<u64>>,
    }

    impl Source for Stalling {
        fn get(
            &self,
            url: &str,
            sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
        ) -> Result<(), String> {
            self.get_from(url, 0, sink).map(|_| ())
        }

        fn get_from(
            &self,
            url: &str,
            from: u64,
            sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
        ) -> Result<bool, String> {
            self.asked.lock().unwrap().push(from);
            let body = &self.served.0[url][from as usize..];
            sink(&body[..body.len().min(self.per_try)])?;
            if body.len() > self.per_try {
                return Err("timed out reading response".into());
            }
            Ok(true)
        }
    }

    fn sha1(bytes: &[u8]) -> String {
        hex(&Sha1::digest(bytes))
    }

    /// A served jar with `members` and asset index listing `assets`, and their objects.
    fn served(members: &[(&str, &[u8])], assets: &[(&str, &[u8])]) -> Served {
        let mut jar = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut jar));
            for (name, bytes) in members {
                zip.start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(bytes).unwrap();
            }
            zip.finish().unwrap();
        }
        let mut files = HashMap::new();
        let mut objects = serde_json::Map::new();
        for (name, bytes) in assets {
            let hash = sha1(bytes);
            objects.insert(
                name.to_string(),
                serde_json::json!({"hash": hash, "size": bytes.len()}),
            );
            files.insert(format!("{OBJECTS}/{}/{hash}", &hash[..2]), bytes.to_vec());
        }
        let index = serde_json::to_vec(&serde_json::json!({ "objects": objects })).unwrap();
        files.insert("https://test/index.json".into(), index);
        files.insert("https://test/client.jar".into(), jar);
        Served(files)
    }

    #[test]
    fn a_jar_unpacks_into_the_prepared_layout_with_indexed_assets_in_place_of_placeholders() {
        let dir = std::env::temp_dir().join(format!("horizon-game-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let resources = dir.join("resources");
        let jar_path = dir.join("client.jar");
        fs::create_dir_all(&dir).unwrap();
        let served = served(
            &[
                ("assets/minecraft/textures/block/stone.png", b"stone"),
                (
                    "assets/minecraft/textures/gui/title/background/panorama_0.png",
                    b"1x1",
                ),
                ("data/minecraft/recipe/torch.json", b"{}"),
                ("pack.png", b"icon"),
                ("net/minecraft/Main.class", b"code"),
            ],
            &[
                ("minecraft/sounds.json", b"{\"a\":1}"),
                ("minecraft/sounds/ambient/cave1.ogg", b"OggS cave"),
                (
                    "minecraft/textures/gui/title/background/panorama_0.png",
                    b"full panorama",
                ),
                ("minecraft/lang/fr_fr.json", b"{\"x\":\"y\"}"),
                ("icons/icon_16x16.png", b"not wanted"),
            ],
        );
        fs::write(&jar_path, &served.0["https://test/client.jar"]).unwrap();
        let index: Value = serde_json::from_slice(&served.0["https://test/index.json"]).unwrap();
        let objects: Vec<(String, String, u64)> = index["objects"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(name, _)| wanted_asset(name))
            .map(|(name, info)| {
                (
                    name.clone(),
                    info["hash"].as_str().unwrap().to_owned(),
                    info["size"].as_u64().unwrap(),
                )
            })
            .collect();
        unpack(&jar_path, &resources, &objects).unwrap();
        assets(&served, &resources, &objects).unwrap();

        let read = |p: &str| fs::read(resources.join(p)).ok();
        assert_eq!(
            read("assets/minecraft/textures/block/stone.png").as_deref(),
            Some(&b"stone"[..])
        );
        assert_eq!(
            read("data/minecraft/recipe/torch.json").as_deref(),
            Some(&b"{}"[..])
        );
        assert_eq!(read("pack.png").as_deref(), Some(&b"icon"[..]));
        assert_eq!(
            read("net/minecraft/Main.class"),
            None,
            "code stays in the jar"
        );
        assert_eq!(
            read("assets/minecraft/textures/gui/title/background/panorama_0.png").as_deref(),
            Some(&b"full panorama"[..]),
            "the index's panorama, not the jar's placeholder"
        );
        assert_eq!(
            read("assets/minecraft/sounds/ambient/cave1.ogg").as_deref(),
            Some(&b"OggS cave"[..])
        );
        assert_eq!(
            read("assets/minecraft/lang/fr_fr.json").as_deref(),
            Some(&b"{\"x\":\"y\"}"[..])
        );
        assert_eq!(
            read("assets/icons/icon_16x16.png"),
            None,
            "only what the game plays"
        );

        // A second run keeps every file: nothing is served now, so any fetch would fail.
        let empty = Served(HashMap::new());
        unpack(&jar_path, &resources, &objects).unwrap();
        assets(&empty, &resources, &objects).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_download_leaves_no_file() {
        let dir =
            std::env::temp_dir().join(format!("horizon-game-files-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut files = HashMap::new();
        files.insert("https://test/a".to_owned(), b"changed".to_vec());
        let path = dir.join("a.ogg");
        let result = download_file(
            &Served(files),
            "https://test/a",
            &path,
            &sha1(b"original"),
            "a.ogg",
            &|_| {},
        );
        assert!(result.is_err());
        assert!(!path.exists() && !dir.join("a.ogg.partial").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stalling_download_goes_on_from_where_it_stopped() {
        let dir =
            std::env::temp_dir().join(format!("horizon-game-files-stall-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let jar: Vec<u8> = (0..100u8).collect();
        let source = Stalling {
            served: Served(HashMap::from([(
                "https://test/jar".to_owned(),
                jar.clone(),
            )])),
            per_try: 40,
            asked: Mutex::new(Vec::new()),
        };
        let path = dir.join("26.3.jar");
        let counted = AtomicU64::new(0);
        download_file(
            &source,
            "https://test/jar",
            &path,
            &sha1(&jar),
            "26.3.jar",
            &|n| {
                counted.fetch_add(n, Relaxed);
            },
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), jar);
        assert_eq!(*source.asked.lock().unwrap(), [0, 40, 80]);
        assert_eq!(counted.load(Relaxed), 100, "each byte counted once");

        // A run that gave up keeps what it got; the next one starts there.
        fs::remove_file(&path).unwrap();
        fs::write(dir.join("26.3.jar.partial"), &jar[..70]).unwrap();
        source.asked.lock().unwrap().clear();
        download_file(
            &source,
            "https://test/jar",
            &path,
            &sha1(&jar),
            "26.3.jar",
            &|_| {},
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), jar);
        assert_eq!(*source.asked.lock().unwrap(), [70]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A sender's files served as the sender serves them, with its list.
    fn sender(files: &[(&str, &[u8])]) -> Served {
        let list: Vec<Value> = files
            .iter()
            .map(|(path, bytes)| {
                serde_json::json!({
                    "path": path,
                    "size": bytes.len(),
                    "sha256": hex(&Sha256::digest(bytes)),
                })
            })
            .collect();
        let mut served: HashMap<String, Vec<u8>> = files
            .iter()
            .map(|(path, bytes)| (format!("http://pc/file/{path}"), bytes.to_vec()))
            .collect();
        served.insert(
            "http://pc/files".into(),
            serde_json::to_vec(&serde_json::json!({"version": "26.3", "files": list})).unwrap(),
        );
        served.insert("http://pc/done".into(), Vec::new());
        Served(served)
    }

    #[test]
    fn the_computers_files_arrive_checked_and_only_once() {
        let dir =
            std::env::temp_dir().join(format!("horizon-game-files-pc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let files: [(&str, &[u8]); 3] = [
            ("facts.json", b"{\"facts\":1}"),
            ("worldgen/noises.json", b"[]"),
            ("horizon-resources.json", b"{\"schema\":7}"),
        ];
        receive(&sender(&files), "http://pc/", &dir, false).unwrap();
        for (path, bytes) in files {
            assert_eq!(fs::read(dir.join(path)).unwrap(), bytes, "{path}");
        }
        // Again, with the computer gone: every file is already whole, so nothing is fetched
        // (but the list).
        let mut list_only = sender(&files);
        list_only.0.retain(|url, _| url == "http://pc/files");
        receive(&list_only, "http://pc/", &dir, false).unwrap();
        // A changed file is fetched again; one that doesn't match its digest is refused whole.
        fs::write(dir.join("facts.json"), b"{\"facts\":0}").unwrap();
        let mut damaged = sender(&files);
        damaged.0.insert(
            "http://pc/file/facts.json".into(),
            b"{\"facts\":2}".to_vec(),
        );
        assert!(receive(&damaged, "http://pc/", &dir, false).is_err());
        assert!(!dir.join("facts.json").exists(), "no wrong copy stays");
        // Nothing outside the folder.
        let intruder: [(&str, &[u8]); 1] = [("../x.png", b"x")];
        assert!(receive(&sender(&intruder), "http://pc/", &dir, false).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn everything_can_come_from_the_computer_in_batches_that_go_on_after_a_cut() {
        let dir =
            std::env::temp_dir().join(format!("horizon-game-files-all-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sound = vec![7u8; 1000];
        let files: [(&str, &[u8]); 5] = [
            ("assets/minecraft/sounds/a.ogg", &sound),
            ("data/minecraft/tags/empty.json", b""),
            ("pack.png", b"png"),
            ("facts.json", b"{\"facts\":1}"),
            ("horizon-resources.json", b"{\"schema\":7}"),
        ];
        // The computer's part only: Mojang's files are left to Mojang's download.
        receive(&sender(&files), "http://pc/", &dir, false).unwrap();
        assert!(!dir.join("assets").exists() && !dir.join("pack.png").exists());
        // Everything, through a batch cut off half way into the sound.
        let source = CutOnce {
            served: sender(&files),
            cut: 500,
            cuts: AtomicUsize::new(0),
        };
        receive(&source, "http://pc/", &dir, true).unwrap();
        for (path, bytes) in files {
            assert_eq!(fs::read(dir.join(path)).unwrap(), bytes, "{path}");
        }
        assert_eq!(
            source.cuts.load(Relaxed),
            2,
            "one batch again after the cut"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_console_asks_and_the_sender_answers_it_alone() {
        // A sender on this test's own port, not the network's.
        let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = sender.local_addr().unwrap();
        let answering = std::thread::spawn(move || {
            let mut buffer = [0u8; 64];
            let (n, from) = sender.recv_from(&mut buffer).unwrap();
            assert_eq!(&buffer[..n], b"HORIZON-FIND 1 26.3");
            sender.send_to(b"HORIZON-SEND 1 40123 26.3", from).unwrap();
        });
        let found = find_sender("26.3", at).unwrap();
        assert_eq!(found.base, "http://127.0.0.1:40123/horizon-vita/1/");
        answering.join().unwrap();
    }

    #[test]
    fn a_sender_announcement_names_where_to_ask() {
        let at = std::net::IpAddr::from([192, 168, 1, 20]);
        let sender = announcement("HORIZON-SEND 1 40123 26.3", at).unwrap();
        assert_eq!(sender.base, "http://192.168.1.20:40123/horizon-vita/1/");
        assert_eq!(sender.version, "26.3");
        assert!(announcement("HORIZON-SEND 2 40123 26.3", at).is_none());
        assert!(announcement("hello", at).is_none());
    }
}
