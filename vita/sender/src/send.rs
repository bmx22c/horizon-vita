//! The sending itself: the prepared files go from this computer to the console over the home
//! network. What the console can't make (horizon-prepare's Java exporters' output) always comes
//! from here; Mojang's own files (the jar's `assets/`, `data/`, `pack.png`, the indexed assets)
//! come from here too when the player chooses From Computer on the console, or from Mojang's
//! servers when they choose From Mojang (its Game Files view,
//! `horizon-client-render/src/game_files.rs`).
//!
//! While the window is open, the sender:
//! - listens on UDP [`DISCOVERY_PORT`] for a console's question, broadcast once a second,
//!   `HORIZON-FIND 1 <game version>`, and answers the console alone with where to ask,
//!   `HORIZON-SEND 1 <http port> <game version>`. The console asks from a port of the moment:
//!   the PS Vita refuses its programs a fixed port to listen on ("Permission denied" binding
//!   UDP 47731, 2026-12-10), while answers to its own questions reach it, as DNS answers do;
//! - answers HTTP on that port: `GET /horizon-vita/1/files`, the list of files
//!   (`{"version", "files": [{"path", "size", "sha256"}]}`), `GET /horizon-vita/1/file/<path>`
//!   for one of them, `POST /horizon-vita/1/batch` with paths a line each for those files' bytes
//!   one after the other (thousands of small files in a few requests), and
//!   `GET /horizon-vita/1/done` once the console has them all.
//!
//! Only the files on the list are served, read-only, and only while the window is open: the
//! player's own copy going to their own console on their own network. Nothing is published.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The UDP port the console listens on for the announcement.
pub const DISCOVERY_PORT: u16 = 47731;
const PREFIX: &str = "/horizon-vita/1/";

#[derive(Clone, PartialEq, Debug)]
pub enum Status {
    /// Listing and hashing the files.
    Preparing,
    /// Announced, no console yet.
    Waiting,
    /// A console (its address) is taking the files: bytes sent of how many.
    Sending {
        to: String,
        done: u64,
        total: u64,
    },
    /// A console said it has everything. The sender stays open for another.
    Sent {
        to: String,
    },
    Failed(String),
}

/// One sending, on threads of its own; it ends when dropped.
pub struct Sender {
    status: Arc<Mutex<Status>>,
    stop: Arc<AtomicBool>,
    port: Arc<AtomicU16>,
}

impl Sender {
    /// Starts sending the prepared files at `resources` (game version `version`).
    pub fn start(resources: PathBuf, version: String) -> Sender {
        let status = Arc::new(Mutex::new(Status::Preparing));
        let stop = Arc::new(AtomicBool::new(false));
        let port = Arc::new(AtomicU16::new(0));
        let shared = Shared {
            status: status.clone(),
            stop: stop.clone(),
            port: port.clone(),
        };
        std::thread::spawn(move || {
            let discovery = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)).map_err(|e| {
                crate::text::trf(
                    "UDP port {port} is taken ({error}). Is Horizon Vita Sender open twice?",
                    &[
                        ("port", &DISCOVERY_PORT.to_string()),
                        ("error", &e.to_string()),
                    ],
                )
            });
            if let Err(e) = discovery.and_then(|d| serve(&resources, &version, &shared, d)) {
                shared.set(Status::Failed(e));
            }
        });
        Sender { status, stop, port }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        stop(&self.stop, &self.port);
    }
}

/// Stops a sending: marks it stopped, then wakes its listener, which waits for a connection.
fn stop(flag: &AtomicBool, port: &AtomicU16) {
    flag.store(true, Relaxed);
    let port = port.load(Relaxed);
    if port != 0 {
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            Duration::from_secs(1),
        );
    }
}

#[derive(Clone)]
struct Shared {
    status: Arc<Mutex<Status>>,
    stop: Arc<AtomicBool>,
    /// The listener's port once it listens.
    port: Arc<AtomicU16>,
}

impl Shared {
    fn set(&self, status: Status) {
        *self.status.lock().unwrap() = status;
    }
    fn get(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }
}

/// Whether the file at `relative` (a prepared folder's path, `/`-separated) goes to the console:
/// not the exporters' own classes, logs, locks or caches, and not `horizon-data.bin` (written
/// for this computer's folder path; the console writes its own).
pub fn sent(relative: &str) -> bool {
    let first = relative.split('/').next().unwrap_or("");
    let name = relative.rsplit('/').next().unwrap_or("");
    !matches!(first, "classes" | "client-classes")
        && name != "horizon-data.bin"
        && !name.starts_with('.')
        && ![".log", ".partial", ".lock", ".vita-cache", ".tmp"]
            .iter()
            .any(|end| name.ends_with(end))
}

/// One file the console takes.
struct File {
    path: String,
    size: u64,
    sha256: String,
}

/// The paths of `root`'s files that go to the console (`/`-separated), in path order with
/// `horizon-resources.json` last (the game's sign that the folder is whole).
pub fn paths(root: &Path) -> Result<Vec<String>, String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
        let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let relative = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if !sent(&relative) {
                continue;
            }
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                walk(root, &path, out)?;
            } else if kind.is_file() {
                out.push(relative);
            }
        }
        Ok(())
    }
    let mut paths = Vec::new();
    walk(root, root, &mut paths)?;
    paths.sort_by_key(|p| (p == "horizon-resources.json", p.clone()));
    if paths.last().map(String::as_str) != Some("horizon-resources.json") {
        return Err("horizon-resources.json is missing".into());
    }
    Ok(paths)
}

/// The files of `root` that go to the console, in [`paths`]' order, with their sizes and hashes.
fn list(root: &Path) -> Result<Vec<File>, String> {
    paths(root)?
        .into_iter()
        .map(|path| {
            let full = root.join(&path);
            let mut file = fs::File::open(&full).map_err(|e| format!("{path}: {e}"))?;
            let mut hash = Sha256::new();
            let mut buffer = vec![0; 256 * 1024];
            let mut size = 0;
            loop {
                let n = file.read(&mut buffer).map_err(|e| format!("{path}: {e}"))?;
                if n == 0 {
                    break;
                }
                size += n as u64;
                hash.update(&buffer[..n]);
            }
            let sha256 = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
            Ok(File { path, size, sha256 })
        })
        .collect()
}

/// Serves until stopped, answering the consoles' questions on `discovery`.
fn serve(
    resources: &Path,
    version: &str,
    shared: &Shared,
    discovery: UdpSocket,
) -> Result<(), String> {
    let files = Arc::new(list(resources)?);
    let listener = TcpListener::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    shared.port.store(port, Relaxed);
    // A timeout lets the answering thread see the window close.
    discovery
        .set_read_timeout(Some(Duration::from_millis(500)))
        .map_err(|e| e.to_string())?;
    let message = format!("HORIZON-SEND 1 {port} {version}");
    let total: u64 = files.iter().map(|f| f.size).sum();
    let sent_bytes = Arc::new(AtomicU64::new(0));
    let index = Arc::new(index_json(version, &files));
    let shared = Arc::new(shared.clone());
    shared.set(Status::Waiting);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut buffer = [0u8; 256];
            while !shared.stopped() {
                let Ok((n, from)) = discovery.recv_from(&mut buffer) else {
                    continue;
                };
                // Any version is answered: a console wanting another says so on its screen.
                if buffer[..n].starts_with(b"HORIZON-FIND 1 ") {
                    let _ = discovery.send_to(message.as_bytes(), from);
                }
            }
        });
        // Each request on its own thread, as soon as it comes: the console asks for one file at
        // a time, so any wait here is paid once per file.
        for stream in listener.incoming() {
            if shared.stopped() {
                return Ok(());
            }
            let Ok(stream) = stream else { continue };
            let Ok(peer) = stream.peer_addr() else {
                continue;
            };
            let (files, index, sent_bytes, shared) = (
                files.clone(),
                index.clone(),
                sent_bytes.clone(),
                shared.clone(),
            );
            let root = resources.to_path_buf();
            std::thread::spawn(move || {
                let _ = answer(
                    stream,
                    peer,
                    &root,
                    &files,
                    &index,
                    total,
                    &sent_bytes,
                    &shared,
                );
            });
        }
        Ok(())
    })
}

fn index_json(version: &str, files: &[File]) -> String {
    serde_json::json!({
        "version": version,
        "files": files.iter().map(|f| serde_json::json!({
            "path": f.path,
            "size": f.size,
            "sha256": f.sha256,
        })).collect::<Vec<_>>(),
    })
    .to_string()
}

/// Answers one request on `stream` from `peer`.
#[allow(clippy::too_many_arguments)]
fn answer(
    stream: TcpStream,
    peer: SocketAddr,
    root: &Path,
    files: &[File],
    index: &str,
    total: u64,
    sent_bytes: &AtomicU64,
    shared: &Shared,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    // The headers: only the body's length matters here.
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut out = stream;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let route = target.strip_prefix(PREFIX);
    let to = peer.ip().to_string();
    let respond = |out: &mut TcpStream, status: &str, kind: &str, length: u64| {
        write!(
            out,
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
        )
    };
    match (method, route) {
        ("GET", Some("files")) => {
            respond(&mut out, "200 OK", "application/json", index.len() as u64)?;
            out.write_all(index.as_bytes())?;
            // A console starting (or starting again): its count starts at nothing.
            sent_bytes.store(0, Relaxed);
            shared.set(Status::Sending { to, done: 0, total });
        }
        ("GET", Some("done")) => {
            respond(&mut out, "204 No Content", "text/plain", 0)?;
            shared.set(Status::Sent { to });
        }
        ("GET", Some(path)) if path.starts_with("file/") => {
            let path = &path["file/".len()..];
            // Only a listed file: the list is what may leave this computer.
            let Some(file) = files.iter().find(|f| f.path == path) else {
                respond(&mut out, "404 Not Found", "text/plain", 0)?;
                return Ok(());
            };
            respond(&mut out, "200 OK", "application/octet-stream", file.size)?;
            let mut buffer = vec![0; 64 * 1024];
            copy(
                root,
                file,
                &mut out,
                &mut buffer,
                &to,
                total,
                sent_bytes,
                shared,
            )?;
        }
        ("POST", Some("batch")) => {
            // The paths, a line each: at most a few thousand.
            if length > 4 << 20 {
                respond(&mut out, "413 Content Too Large", "text/plain", 0)?;
                return Ok(());
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body)?;
            let body = String::from_utf8_lossy(&body);
            // Only listed files: the list is what may leave this computer.
            let Some(batch) = body
                .lines()
                .filter(|line| !line.is_empty())
                .map(|path| files.iter().find(|f| f.path == path))
                .collect::<Option<Vec<&File>>>()
            else {
                respond(&mut out, "404 Not Found", "text/plain", 0)?;
                return Ok(());
            };
            let length = batch.iter().map(|f| f.size).sum();
            respond(&mut out, "200 OK", "application/octet-stream", length)?;
            let mut buffer = vec![0; 64 * 1024];
            for file in batch {
                copy(
                    root,
                    file,
                    &mut out,
                    &mut buffer,
                    &to,
                    total,
                    sent_bytes,
                    shared,
                )?;
            }
        }
        _ => respond(&mut out, "404 Not Found", "text/plain", 0)?,
    }
    out.flush()
}

/// Writes `file` to `out` (exactly its listed size), counting it as sent to `to`.
#[allow(clippy::too_many_arguments)]
fn copy(
    root: &Path,
    file: &File,
    out: &mut TcpStream,
    buffer: &mut [u8],
    to: &str,
    total: u64,
    sent_bytes: &AtomicU64,
    shared: &Shared,
) -> std::io::Result<()> {
    let mut source = fs::File::open(root.join(&file.path))?;
    let mut left = file.size;
    while left > 0 {
        if shared.stopped() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let n = source.read(buffer)?;
        if n == 0 {
            // Shorter than listed (changed since): the console's check refuses it.
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        let n = n.min(left as usize);
        out.write_all(&buffer[..n])?;
        left -= n as u64;
        let done = sent_bytes.fetch_add(n as u64, Relaxed) + n as u64;
        if matches!(shared.get(), Status::Sending { .. }) {
            shared.set(Status::Sending {
                to: to.to_owned(),
                done: done.min(total),
                total,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prepared_files_are_sent_but_this_computers_own() {
        for kept in [
            "facts.json",
            "gameplay-facts.json",
            "worldgen/blocks/stone.json",
            "biome-parameters/overworld.json",
            "horizon-resources.json",
            "occlusion.nbt",
            "assets/minecraft/sounds.json",
            "data/minecraft/recipe/torch.json",
            "pack.png",
            "asset-index.json",
        ] {
            assert!(sent(kept), "{kept}");
        }
        for left in [
            "horizon-data.bin",
            "classes/Oracle.class",
            "client-classes/A.class",
            "export.log",
            ".horizon-prepare.lock",
            ".last-used",
            "block-facts.vita-cache",
        ] {
            assert!(!sent(left), "{left}");
        }
    }

    /// A plain HTTP/1.1 GET: the status code and the body.
    fn get(port: u16, path: &str) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(stream, "GET {PREFIX}{path} HTTP/1.1\r\nHost: test\r\n\r\n").unwrap();
        reply(stream)
    }

    /// A plain HTTP/1.1 POST of `body`: the status code and the body.
    fn post(port: u16, path: &str, body: &str) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            stream,
            "POST {PREFIX}{path} HTTP/1.1\r\nHost: test\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        reply(stream)
    }

    fn reply(mut stream: TcpStream) -> (u16, Vec<u8>) {
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        let split = reply.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&reply[..split]);
        let code = head.split(' ').nth(1).unwrap().parse().unwrap();
        (code, reply[split + 4..].to_vec())
    }

    #[test]
    fn a_console_gets_the_listed_files_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("worldgen")).unwrap();
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::create_dir_all(root.join("classes")).unwrap();
        fs::write(root.join("facts.json"), b"{\"facts\":1}").unwrap();
        fs::write(root.join("worldgen/noises.json"), b"[]").unwrap();
        fs::write(root.join("assets/icon.png"), b"png").unwrap();
        fs::write(root.join("classes/Secret.class"), b"no").unwrap();
        fs::write(root.join("horizon-resources.json"), b"{}").unwrap();

        // Questions on this test's own port, not the network's.
        let discovery = UdpSocket::bind("127.0.0.1:0").unwrap();
        let ask = discovery.local_addr().unwrap();
        let shared = Shared {
            status: Arc::new(Mutex::new(Status::Preparing)),
            stop: Arc::new(AtomicBool::new(false)),
            port: Arc::new(AtomicU16::new(0)),
        };
        let (status, flag, listening) = (
            shared.status.clone(),
            shared.stop.clone(),
            shared.port.clone(),
        );
        let root_owned = root.to_path_buf();
        let server = std::thread::spawn(move || serve(&root_owned, "26.3", &shared, discovery));
        // A console's question, from a port of the moment; the answer comes back to it.
        let console = UdpSocket::bind("127.0.0.1:0").unwrap();
        console
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut buffer = [0; 256];
        let (n, _) = (0..50)
            .find_map(|_| {
                console.send_to(b"HORIZON-FIND 1 26.3", ask).unwrap();
                console.recv_from(&mut buffer).ok()
            })
            .expect("an answer");
        let text = std::str::from_utf8(&buffer[..n]).unwrap();
        assert!(
            text.starts_with("HORIZON-SEND 1 ") && text.ends_with(" 26.3"),
            "{text}"
        );
        let port: u16 = text.split(' ').nth(2).unwrap().parse().unwrap();

        let (code, index) = get(port, "files");
        assert_eq!(code, 200);
        let index: serde_json::Value = serde_json::from_slice(&index).unwrap();
        let names: Vec<&str> = index["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "assets/icon.png",
                "facts.json",
                "worldgen/noises.json",
                "horizon-resources.json"
            ]
        );
        assert_eq!(
            get(port, "file/facts.json"),
            (200, b"{\"facts\":1}".to_vec())
        );
        assert_eq!(
            get(port, "file/classes/Secret.class").0,
            404,
            "unlisted files stay"
        );
        // Several files in one answer, one after the other.
        assert_eq!(
            post(
                port,
                "batch",
                "facts.json\nassets/icon.png\nworldgen/noises.json"
            ),
            (200, b"{\"facts\":1}png[]".to_vec())
        );
        assert_eq!(
            post(port, "batch", "facts.json\nclasses/Secret.class").0,
            404
        );
        assert_eq!(get(port, "file/../../etc/passwd").0, 404);
        assert_eq!(get(port, "done").0, 204);
        assert!(matches!(*status.lock().unwrap(), Status::Sent { .. }));

        // Open for the next console until the window closes.
        assert_eq!(get(port, "files").0, 200);
        stop(&flag, &listening);
        server.join().unwrap().unwrap();
    }
}
