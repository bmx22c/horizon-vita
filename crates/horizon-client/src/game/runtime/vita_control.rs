//! `horizon-ctl`'s commands from a file on the PS Vita, which has no Unix socket for them: for
//! development, driving the game in an emulator (Vita3K keeps `ux0:` in a host folder) or on a
//! console over FTP.
//!
//! Off until the folder `ux0:data/horizon/ctl` exists. Then each line appended to
//! `ctl/commands.txt` runs once, as a control socket line (`docs/horizon-ctl-commands.md`), and its
//! answer is appended to `ctl/answers.txt` as `N <json>`, N counting the lines from 1. The file is
//! read about once a second; lines there when the game starts count as read.
#![cfg(target_os = "vita")]

use super::event_loop::EventLoopCtl;
use super::*;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};

const FOLDER: &str = "ux0:/data/horizon/ctl";
/// Frames between reads of the file.
const EVERY: u64 = 30;

struct FileControl {
    /// Bytes of `commands.txt` already run, and the lines among them.
    read: u64,
    lines: u64,
    /// Commands whose answer comes later (`ui`, waits).
    waiting: Vec<(u64, Receiver<String>)>,
}

static CONTROL: Mutex<Option<FileControl>> = Mutex::new(None);

impl Game<'_> {
    pub(super) fn poll_vita_control(&mut self, event_loop: &dyn EventLoopCtl) {
        if self.serving.is_some() || self.frames % EVERY != 0 {
            return;
        }
        let folder = std::path::Path::new(FOLDER);
        let mut control = CONTROL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let control = match &mut *control {
            Some(control) => control,
            None => {
                if !folder.is_dir() {
                    return;
                }
                let read = std::fs::metadata(folder.join("commands.txt")).map_or(0, |m| m.len());
                log::info!("Horizon: control commands from {FOLDER}/commands.txt");
                control.insert(FileControl {
                    read,
                    lines: 0,
                    waiting: Vec::new(),
                })
            }
        };
        let mut answers = Vec::new();
        control.waiting.retain(|(n, reply)| match reply.try_recv() {
            Ok(answer) => {
                answers.push((*n, answer));
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => false,
        });
        let mut new = String::new();
        if let Ok(mut file) = std::fs::File::open(folder.join("commands.txt"))
            && file.seek(SeekFrom::Start(control.read)).is_ok()
        {
            let _ = file.read_to_string(&mut new);
        }
        // Whole lines only: a line still being written waits for the next read.
        let complete = new.rfind('\n').map_or(0, |end| end + 1);
        control.read += complete as u64;
        for line in new[..complete].lines() {
            control.lines += 1;
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let n = control.lines;
            let (reply, answer) = channel();
            let value = match self.control_command(line, &reply, event_loop) {
                Ok(Some(value)) => value.to_string(),
                Ok(None) => {
                    control.waiting.push((n, answer));
                    continue;
                }
                Err(e) => serde_json::json!({ "error": e.to_string() }).to_string(),
            };
            answers.push((n, value));
        }
        if answers.is_empty() {
            return;
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join("answers.txt"))
        {
            for (n, answer) in answers {
                let _ = writeln!(file, "{n} {answer}");
            }
        }
    }
}
