// SPDX-License-Identifier: GPL-3.0-or-later
//! Off-thread bounded log writer (`mp-log`) for `GotTwoApplesMP.log` and `profile.log`.
//!
//! Design (S5 §4):
//! - One persistent `BufWriter<File>` per file (never open/close per line on game/Present threads).
//! - Bounded `sync_channel` (`try_send` only; drops increment an atomic counter instead of blocking).
//! - Flushed every 250 ms and immediately on important lines or shutdown.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const LOG_CHANNEL_CAPACITY: usize = 512;
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);

enum LogMsg {
    Line { important: bool, text: String },
    Profile(String),
    Flush,
    Shutdown,
}

/// Cloneable, lock-free-send handle to the dedicated `mp-log` writer thread.
#[derive(Clone)]
pub struct LogHandle {
    tx: SyncSender<LogMsg>,
    dropped: Arc<AtomicU64>,
    join: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl LogHandle {
    /// Spawns the background `mp-log` writer thread writing to `log_path` (and lazily opening
    /// `profile_path` when profiler output arrives).
    pub fn start(log_path: PathBuf, profile_path: PathBuf) -> Self {
        let (tx, rx) = mpsc::sync_channel::<LogMsg>(LOG_CHANNEL_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));

        let handle = std::thread::Builder::new()
            .name("mp-log".into())
            .spawn(move || run_log_thread(log_path, profile_path, rx))
            .ok();

        Self {
            tx,
            dropped,
            join: Arc::new(Mutex::new(handle)),
        }
    }

    /// Enqueues a regular log line (flushed within 250 ms). Never blocks the caller.
    pub fn info(&self, msg: impl Into<String>) {
        self.send_line(false, format!("INFO  | {}", msg.into()));
    }

    /// Enqueues an important log line and flushes immediately on the writer thread.
    pub fn important(&self, msg: impl Into<String>) {
        self.send_line(true, format!("INFO  | {}", msg.into()));
    }

    /// Enqueues a warning line and flushes immediately on the writer thread.
    pub fn warn(&self, msg: impl Into<String>) {
        self.send_line(true, format!("WARN  | {}", msg.into()));
    }

    /// Enqueues an error line and flushes immediately on the writer thread.
    pub fn error(&self, msg: impl Into<String>) {
        self.send_line(true, format!("ERROR | {}", msg.into()));
    }

    /// Enqueues a pre-formatted `profile.log` summary or hitch block. Never blocks the caller.
    pub fn profile(&self, block: String) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(LogMsg::Profile(block)) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Requests an asynchronous flush of both buffered writers.
    pub fn flush(&self) {
        let _ = self.tx.try_send(LogMsg::Flush);
    }

    /// Cumulative number of messages dropped because the bounded channel was full.
    #[inline]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Signals the log writer thread to flush and exit, then joins it.
    pub fn shutdown(&self) {
        let _ = self.tx.send(LogMsg::Shutdown);
        if let Ok(mut guard) = self.join.lock()
            && let Some(h) = guard.take()
        {
            let _ = h.join();
        }
    }

    fn send_line(&self, important: bool, body: String) {
        let line = format!("{} | {body}\r\n", format_local_hms_ms());
        match self.tx.try_send(LogMsg::Line {
            important,
            text: line,
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

fn open_append_writer(path: &PathBuf) -> Option<BufWriter<File>> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    Some(BufWriter::with_capacity(8 * 1024, file))
}

fn run_log_thread(log_path: PathBuf, profile_path: PathBuf, rx: mpsc::Receiver<LogMsg>) {
    let mut main_writer = open_append_writer(&log_path);
    let mut prof_writer: Option<BufWriter<File>> = None;
    let mut main_dirty = false;
    let mut prof_dirty = false;

    loop {
        match rx.recv_timeout(FLUSH_INTERVAL) {
            Ok(LogMsg::Line { important, text }) => {
                if main_writer.is_none() {
                    main_writer = open_append_writer(&log_path);
                }
                if let Some(w) = main_writer.as_mut() {
                    let _ = w.write_all(text.as_bytes());
                    if important {
                        let _ = w.flush();
                        main_dirty = false;
                    } else {
                        main_dirty = true;
                    }
                }
            }
            Ok(LogMsg::Profile(block)) => {
                if prof_writer.is_none() {
                    prof_writer = open_append_writer(&profile_path);
                }
                if let Some(w) = prof_writer.as_mut() {
                    let _ = w.write_all(block.as_bytes());
                    let _ = w.flush();
                    prof_dirty = false;
                }
            }
            Ok(LogMsg::Flush) => {
                if main_dirty && let Some(w) = main_writer.as_mut() {
                    let _ = w.flush();
                    main_dirty = false;
                }
                if prof_dirty && let Some(w) = prof_writer.as_mut() {
                    let _ = w.flush();
                    prof_dirty = false;
                }
            }
            Ok(LogMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                if let Some(w) = main_writer.as_mut() {
                    let _ = w.flush();
                }
                if let Some(w) = prof_writer.as_mut() {
                    let _ = w.flush();
                }
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if main_dirty && let Some(w) = main_writer.as_mut() {
                    let _ = w.flush();
                    main_dirty = false;
                }
                if prof_dirty && let Some(w) = prof_writer.as_mut() {
                    let _ = w.flush();
                    prof_dirty = false;
                }
            }
        }
    }
}

/// Formats local wall-clock time as `HH:MM:SS` (for `profile.log` S5 §5.3 lines).
pub fn format_local_hms() -> String {
    let (h, m, s, _) = local_hms_ms();
    format!("{h:02}:{m:02}:{s:02}")
}

/// Formats local wall-clock time as `HH:MM:SS.mmm` (for `GotTwoApplesMP.log`).
pub fn format_local_hms_ms() -> String {
    let (h, m, s, ms) = local_hms_ms();
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

#[cfg(windows)]
fn local_hms_ms() -> (u16, u16, u16, u16) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: SYSTEMTIME = unsafe { core::mem::zeroed() };
    // SAFETY: `st` is a valid stack-allocated `SYSTEMTIME`.
    unsafe { GetLocalTime(&mut st) };
    (st.wHour, st.wMinute, st.wSecond, st.wMilliseconds)
}

#[cfg(not(windows))]
fn local_hms_ms() -> (u16, u16, u16, u16) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() % 86_400;
    let h = (total_secs / 3600) as u16;
    let m = ((total_secs % 3600) / 60) as u16;
    let s = (total_secs % 60) as u16;
    let ms = dur.subsec_millis() as u16;
    (h, m, s, ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn log_writer_flushes_important_regular_and_profile_lines() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("GotTwoApplesMP.log");
        let prof_path = dir.path().join("profile.log");

        let log = LogHandle::start(log_path.clone(), prof_path.clone());
        log.important("startup banner");
        log.info("regular buffered line");
        log.profile("12:00:00 | 60 fps\r\n".into());
        log.shutdown();

        let main_text = std::fs::read_to_string(&log_path).expect("read main log");
        assert!(main_text.contains("startup banner"));
        assert!(main_text.contains("regular buffered line"));

        let prof_text = std::fs::read_to_string(&prof_path).expect("read profile log");
        assert!(prof_text.contains("12:00:00 | 60 fps"));
        assert_eq!(log.dropped_count(), 0);
    }
}
