// SPDX-License-Identifier: GPL-3.0-or-later
//! Manages a bundled `cloudflared` subprocess so the host can share a
//! `https://<random>.trycloudflare.com` URL (or a Named Cloudflare Tunnel) without exposing their
//! public IP address or forwarding router ports.
//!
//! On Windows, `cloudflared.exe` is started with `CREATE_NO_WINDOW` and attached to a Win32 Job
//! Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) so it can never linger as an orphan process even
//! if the game or dedicated server crashes. All Windows APIs live behind `#[cfg(windows)]`.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Default filename of the bundled Cloudflare Tunnel binary.
#[cfg(windows)]
pub const CLOUDFLARED_BIN_NAME: &str = "cloudflared.exe";
#[cfg(not(windows))]
pub const CLOUDFLARED_BIN_NAME: &str = "cloudflared";

/// Default filename where a standalone server writes its active tunnel URL (removed on stop).
pub const TUNNEL_URL_FILE_NAME: &str = "tunnel-url.txt";

/// Where the Cloudflare Tunnel setup stands. Cheap to clone; read via [`TunnelState`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum TunnelStatus {
    /// Turned off (`tunnel = false`).
    #[default]
    Off,
    /// Starting `cloudflared` and waiting for Cloudflare to assign a URL.
    Starting,
    /// Tunnel is live: friends join at this URL (host public IP stays hidden).
    Ready(String),
    /// `cloudflared` could not be found at the configured path, data dir, beside the exe, or on `PATH`.
    MissingBinary,
    /// `cloudflared` exited or failed before establishing a tunnel.
    Failed(String),
}

impl TunnelStatus {
    /// The public tunnel URL friends join at, once ready.
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Ready(u) => Some(u.as_str()),
            _ => None,
        }
    }

    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Starting)
    }

    /// One-line human description for logs and the in-game menu.
    pub fn describe(&self) -> String {
        match self {
            Self::Off => "Cloudflare Tunnel is off.".to_owned(),
            Self::Starting => "Starting Cloudflare Tunnel (hiding your public IP)...".to_owned(),
            Self::Ready(url) => format!("Friends join at {url} (public IP hidden)"),
            Self::MissingBinary => format!(
                "Cloudflare Tunnel could not start: {CLOUDFLARED_BIN_NAME} not found next to the server, in the MP data folder, or on PATH."
            ),
            Self::Failed(why) => format!("Cloudflare Tunnel failed ({why})."),
        }
    }
}

/// Shared [`TunnelStatus`] safe to poll every frame from the game or console thread.
#[derive(Clone, Debug, Default)]
pub struct TunnelState(Arc<Mutex<TunnelStatus>>);

impl TunnelState {
    pub fn new(initial: TunnelStatus) -> Self {
        Self(Arc::new(Mutex::new(initial)))
    }

    pub fn get(&self) -> TunnelStatus {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, s: TunnelStatus) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    pub fn url(&self) -> Option<String> {
        self.get().url().map(str::to_owned)
    }
}

/// Options for launching [`TunnelRunner`].
#[derive(Clone, Debug, Default)]
pub struct TunnelOptions {
    /// Explicit path to `cloudflared` (checked first).
    pub binary: Option<PathBuf>,
    /// Optional DLL/app data folder searched for `cloudflared` (checked second).
    pub data_dir: Option<PathBuf>,
    /// Optional Named Cloudflare Tunnel token (`tunnel run --token ...`). Empty = Quick Tunnel.
    pub token: String,
    /// Optional custom URL to display when using a Named Cloudflare Tunnel token.
    pub custom_url: String,
    /// Optional file where the active tunnel URL is written while running and deleted on stop.
    pub url_file: Option<PathBuf>,
}

/// Locates `cloudflared` from:
/// 1. `override_path` (if provided and exists),
/// 2. `data_dir` (e.g. the MP DLL's data folder),
/// 3. beside `std::env::current_exe()`,
/// 4. `PATH`.
pub fn find_cloudflared(override_path: Option<&Path>, data_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = override_path
        && p.is_file()
    {
        return Some(p.to_path_buf());
    }
    if let Some(dir) = data_dir {
        let cand = dir.join(CLOUDFLARED_BIN_NAME);
        if cand.is_file() {
            return Some(cand);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let beside = dir.join(CLOUDFLARED_BIN_NAME);
        if beside.is_file() {
            return Some(beside);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(CLOUDFLARED_BIN_NAME);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Extracts and strictly validates a `https://<subdomain>.trycloudflare.com` URL from a
/// `cloudflared` log line.
pub fn extract_trycloudflare_url(line: &str) -> Option<String> {
    let mut rest = line;
    while let Some(idx) = rest.find("https://") {
        let after = &rest[idx + "https://".len()..];
        let host_len = after
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '|' | '"' | '\'' | ')' | ']' | '>' | '/')
            })
            .unwrap_or(after.len());
        let host = &after[..host_len];
        if is_valid_trycloudflare_host(host) {
            return Some(format!("https://{host}"));
        }
        rest = &rest[idx + "https://".len()..];
    }
    None
}

fn is_valid_trycloudflare_host(host: &str) -> bool {
    const SUFFIX: &str = ".trycloudflare.com";
    let Some(sub) = host.strip_suffix(SUFFIX) else {
        return false;
    };
    if sub.is_empty() || sub.len() > 63 || sub.starts_with('-') || sub.ends_with('-') {
        return false;
    }
    sub.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Supervises a running `cloudflared` child process; dropping it terminates the tunnel cleanly.
pub struct TunnelRunner {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    #[cfg(windows)]
    _job: Option<win_job::KillOnCloseJob>,
    url_file: Option<PathBuf>,
    thread: Option<JoinHandle<()>>,
}

impl TunnelRunner {
    pub fn start(
        ws_port: u16,
        opts: TunnelOptions,
        state: TunnelState,
        on_line: impl Fn(String) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));

        let Some(bin) = find_cloudflared(opts.binary.as_deref(), opts.data_dir.as_deref()) else {
            state.set(TunnelStatus::MissingBinary);
            on_line(TunnelStatus::MissingBinary.describe());
            return Self {
                stop,
                child: child_slot,
                #[cfg(windows)]
                _job: None,
                url_file: None,
                thread: None,
            };
        };

        state.set(TunnelStatus::Starting);

        let mut cmd = Command::new(&bin);
        let named = !opts.token.trim().is_empty();
        if named {
            cmd.args(["tunnel", "--no-autoupdate", "run", "--token", opts.token.trim()]);
        } else {
            cmd.args([
                "tunnel",
                "--no-autoupdate",
                "--url",
                &format!("http://127.0.0.1:{ws_port}"),
            ]);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let st = TunnelStatus::Failed(format!("could not run {}: {e}", bin.display()));
                on_line(st.describe());
                state.set(st);
                return Self {
                    stop,
                    child: child_slot,
                    #[cfg(windows)]
                    _job: None,
                    url_file: None,
                    thread: None,
                };
            }
        };

        #[cfg(windows)]
        let job = win_job::KillOnCloseJob::attach(&child);

        let stderr = child.stderr.take();
        *child_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);

        let stop_bg = stop.clone();
        let child_bg = child_slot.clone();
        let url_file_bg = opts.url_file.clone();
        let custom_url = opts.custom_url.trim().to_owned();

        let thread = std::thread::Builder::new()
            .name("g2a-mp-tunnel".into())
            .spawn(move || {
                let mut announced = false;
                let mut pending_url: Option<String> = None;
                let mut last_err = String::new();

                if let Some(err_pipe) = stderr {
                    let reader = BufReader::new(err_pipe);
                    for line in reader.lines() {
                        if stop_bg.load(Ordering::Relaxed) {
                            break;
                        }
                        let Ok(line) = line else { break };
                        let trimmed = line.trim();
                        if trimmed.contains("ERR ")
                            || trimmed.contains("FTL ")
                            || trimmed.contains("failed")
                        {
                            last_err = trimmed.chars().take(160).collect();
                        }
                        if !announced {
                            if !named && pending_url.is_none() {
                                pending_url = extract_trycloudflare_url(trimmed);
                            }
                            let registered = trimmed.contains("Registered tunnel connection");
                            let ready_url = if named && registered {
                                Some(if custom_url.is_empty() {
                                    "Named Cloudflare Tunnel (configured in Cloudflare dashboard)"
                                        .to_owned()
                                } else {
                                    custom_url.clone()
                                })
                            } else if !named && registered {
                                pending_url.take()
                            } else {
                                None
                            };

                            if let Some(url) = ready_url {
                                announced = true;
                                if let Some(ref path) = url_file_bg {
                                    let _ = std::fs::write(path, format!("{url}\n"));
                                }
                                let st = TunnelStatus::Ready(url);
                                on_line(st.describe());
                                state.set(st);
                            }
                        }
                    }
                }

                if !stop_bg.load(Ordering::Relaxed) {
                    let exit_note = {
                        let mut guard = child_bg.lock().unwrap_or_else(|e| e.into_inner());
                        guard
                            .as_mut()
                            .and_then(|c| c.wait().ok())
                            .map(|s| format!("exited with {s}"))
                    };
                    if let Some(ref path) = url_file_bg {
                        let _ = std::fs::remove_file(path);
                    }
                    let why = if !last_err.is_empty() {
                        last_err
                    } else {
                        exit_note.unwrap_or_else(|| "cloudflared stopped unexpectedly".to_owned())
                    };
                    let st = TunnelStatus::Failed(why);
                    on_line(st.describe());
                    state.set(st);
                }
            })
            .ok();

        Self {
            stop,
            child: child_slot,
            #[cfg(windows)]
            _job: job,
            url_file: opts.url_file,
            thread,
        }
    }
}

impl Drop for TunnelRunner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(ref path) = self.url_file {
            let _ = std::fs::remove_file(path);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Minimal Win32 Job Object wrapper (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) using zero external
/// crates so `cloudflared.exe` always terminates if the host process exits or crashes.
#[cfg(windows)]
mod win_job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    type Handle = *mut c_void;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> Handle;
        fn SetInformationJobObject(
            h_job: Handle,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
    }

    pub struct KillOnCloseJob(Handle);

    // SAFETY: Win32 job handles are kernel handles that can be closed from any thread.
    unsafe impl Send for KillOnCloseJob {}
    unsafe impl Sync for KillOnCloseJob {}

    impl KillOnCloseJob {
        pub fn attach(child: &Child) -> Option<Self> {
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return None;
                }
                let mut info = JobObjectExtendedLimitInformation::default();
                info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&raw const info).cast::<c_void>(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                );
                if ok == 0 {
                    CloseHandle(job);
                    return None;
                }
                let proc_handle = child.as_raw_handle();
                if AssignProcessToJobObject(job, proc_handle) == 0 {
                    CloseHandle(job);
                    return None;
                }
                Some(Self(job))
            }
        }
    }

    impl Drop for KillOnCloseJob {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_valid_trycloudflare_urls_and_rejects_bad_hosts() {
        assert_eq!(
            extract_trycloudflare_url(
                "2026-12-10T01:00:00Z INF |  https://bright-river-stone-42.trycloudflare.com  |"
            ),
            Some("https://bright-river-stone-42.trycloudflare.com".to_owned())
        );
        assert_eq!(
            extract_trycloudflare_url("Visit https://alpha-beta.trycloudflare.com/somepath now"),
            Some("https://alpha-beta.trycloudflare.com".to_owned())
        );
        assert_eq!(extract_trycloudflare_url("https://trycloudflare.com"), None);
        assert_eq!(extract_trycloudflare_url("https://.trycloudflare.com"), None);
        assert_eq!(extract_trycloudflare_url("https://evil.example.com"), None);
        assert_eq!(extract_trycloudflare_url("https://sub.domain.trycloudflare.com"), None);
        assert_eq!(extract_trycloudflare_url("https://-bad.trycloudflare.com"), None);
        assert_eq!(extract_trycloudflare_url("https://BAD-CAPS.trycloudflare.com"), None);
    }

    #[test]
    fn finds_cloudflared_in_data_dir() {
        let dir = std::env::temp_dir().join(format!("g2a-mp-cfd-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join(CLOUDFLARED_BIN_NAME);
        std::fs::write(&fake, b"stub").unwrap();
        assert_eq!(find_cloudflared(None, Some(&dir)), Some(fake));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
