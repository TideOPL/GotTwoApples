// SPDX-License-Identifier: GPL-3.0-or-later
//! In-process `gottwoapples-mp-server` hosting manager, `cloudflared.exe` path lookup, and Host
//! page status formatting.

use std::net::IpAddr;
use std::path::PathBuf;

use gottwoapples_mp_server::{
    Config as ServerConfig, LogLevel, Logger as ServerLogger, ServerHandle, TunnelStatus,
    UpnpStatus, local_addresses, start as start_mp_server, tunnel::CLOUDFLARED_BIN_NAME,
};

use crate::config::MpConfig;
use crate::logger::LogHandle;
use crate::paths::MpPaths;

/// Default note displayed on the Host page when Cloudflare Tunnel is turned off.
pub const DIRECT_HOST_NOTE: &str =
    "Friends need your public IP and an open port (UPnP attempted)";

/// Resolves `cloudflared.exe` in canonical MP order:
/// 1. `<data dir>\cloudflared.exe` (e.g. `<LarpRoot>\mods\GotTwoApplesMP\cloudflared.exe`)
/// 2. `<LarpRoot>\bin\GotTwoApples\cloudflared.exe`
///
/// Returns `None` if neither file exists on disk (allowing `mp-server` to check its own fallback
/// paths or report `TunnelStatus::MissingBinary`).
pub fn resolve_cloudflared_path(paths: &MpPaths) -> Option<PathBuf> {
    let in_data = paths.data_dir.join(CLOUDFLARED_BIN_NAME);
    if in_data.is_file() {
        return Some(in_data);
    }
    if let Some(root) = &paths.larp_root {
        let in_bin = root
            .join("bin")
            .join("GotTwoApples")
            .join(CLOUDFLARED_BIN_NAME);
        if in_bin.is_file() {
            return Some(in_bin);
        }
    }
    None
}

/// Snapshot of the in-process server's hosting status for the Host menu page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostStatusSnapshot {
    pub active: bool,
    pub use_tunnel: bool,
    pub port: u16,
    /// Human-readable status line shown on the Host page.
    pub status_line: String,
    /// Secondary network / UPnP / tunnel guidance note.
    pub note_line: String,
    /// Value copied to the clipboard when "Copy Link" is triggered (`None` while tunnel is starting).
    pub share_link: Option<String>,
}

impl HostStatusSnapshot {
    /// Status shown on the Host page while not hosting.
    pub fn idle(use_tunnel: bool) -> Self {
        Self {
            active: false,
            use_tunnel,
            port: 0,
            status_line: "Not hosting".to_owned(),
            note_line: if use_tunnel {
                "Cloudflare Tunnel on (public IP hidden)".to_owned()
            } else {
                DIRECT_HOST_NOTE.to_owned()
            },
            share_link: None,
        }
    }

    /// Status shown on the Host page if starting the in-process server failed.
    pub fn error(use_tunnel: bool, err: impl Into<String>) -> Self {
        Self {
            active: false,
            use_tunnel,
            port: 0,
            status_line: err.into(),
            note_line: if use_tunnel {
                "Cloudflare Tunnel on (public IP hidden)".to_owned()
            } else {
                DIRECT_HOST_NOTE.to_owned()
            },
            share_link: None,
        }
    }
}

/// Owns the running in-process [`ServerHandle`] and formats its live status.
pub struct HostManager {
    handle: Option<ServerHandle>,
    use_tunnel: bool,
    lan_display: String,
}

impl HostManager {
    pub fn new() -> Self {
        Self {
            handle: None,
            use_tunnel: false,
            lan_display: String::new(),
        }
    }

    /// Returns `true` if an in-process `mp-server` is currently running.
    #[inline]
    pub fn is_hosting(&self) -> bool {
        self.handle.is_some()
    }

    /// Bound UDP port of the active in-process server, if hosting.
    pub fn bound_port(&self) -> Option<u16> {
        self.handle.as_ref().map(ServerHandle::port)
    }

    /// Starts `mp-server` in-process using `config` and `paths`, returning the bound UDP port that
    /// the local client should connect to on `127.0.0.1:<port>`.
    pub fn start(
        &mut self,
        config: &MpConfig,
        paths: &MpPaths,
        logger: Option<LogHandle>,
    ) -> Result<u16, String> {
        self.stop();

        let cloudflared_path = resolve_cloudflared_path(paths);
        let server_logger = match logger.clone() {
            Some(log) => ServerLogger::with_callback(move |level, msg| match level {
                LogLevel::Error => log.error(format!("[server] {msg}")),
                LogLevel::Warn => log.warn(format!("[server] {msg}")),
                LogLevel::Info => log.info(format!("[server] {msg}")),
                LogLevel::Debug => {}
            }),
            None => ServerLogger::new(),
        };

        let server_cfg = ServerConfig {
            name: format!("{}'s game", config.player_name),
            host_name: Some(config.player_name.clone()),
            port: config.server_port,
            max_players: config.max_players,
            public: config.public,
            tunnel: config.use_tunnel,
            upnp: !config.use_tunnel,
            cloudflared_path,
            data_dir: Some(paths.data_dir.clone()),
            logger: server_logger,
            ..ServerConfig::default()
        };

        let handle = start_mp_server(server_cfg).map_err(|e| {
            format!(
                "Could not host on UDP port {}: {e}",
                config.server_port
            )
        })?;
        let port = handle.port();
        let lan_display = format_lan_endpoint(local_addresses(), port);

        if let Some(ref log) = logger {
            if config.use_tunnel {
                log.important(format!(
                    "In-process mp-server started on 127.0.0.1:{port} (max {}, Cloudflare Tunnel starting)",
                    config.max_players
                ));
            } else {
                log.important(format!(
                    "In-process mp-server started on {lan_display} (max {}, UPnP attempted)",
                    config.max_players
                ));
            }
        }

        self.handle = Some(handle);
        self.use_tunnel = config.use_tunnel;
        self.lan_display = lan_display;
        Ok(port)
    }

    /// Cleanly stops the in-process server (disconnects clients, kills `cloudflared`, closes WS/UDP,
    /// removes any UPnP mapping).
    pub fn stop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.stop();
        }
        self.lan_display.clear();
    }

    /// Kicks a connected player from the in-process server by `player_id` with an optional reason.
    /// Returns `false` when no in-process server is active.
    pub fn kick_player(&self, player_id: u16, reason: Option<String>) -> bool {
        let Some(handle) = &self.handle else {
            return false;
        };
        handle.kick(player_id, reason);
        true
    }

    /// Queries the current Host page status snapshot without blocking.
    pub fn status_snapshot(&self, configured_use_tunnel: bool) -> HostStatusSnapshot {
        let Some(handle) = &self.handle else {
            return HostStatusSnapshot::idle(configured_use_tunnel);
        };
        let port = handle.port();
        if self.use_tunnel {
            match handle.tunnel_status() {
                TunnelStatus::Starting | TunnelStatus::Off => HostStatusSnapshot {
                    active: true,
                    use_tunnel: true,
                    port,
                    status_line: "Starting tunnel...".to_owned(),
                    note_line: "Waiting for Cloudflare Tunnel URL (public IP hidden)".to_owned(),
                    share_link: None,
                },
                TunnelStatus::Ready(url) => HostStatusSnapshot {
                    active: true,
                    use_tunnel: true,
                    port,
                    status_line: format!("Hosting \u{00B7} share link: {url}"),
                    note_line: "Public IP hidden via Cloudflare Tunnel".to_owned(),
                    share_link: Some(url),
                },
                TunnelStatus::MissingBinary => HostStatusSnapshot {
                    active: true,
                    use_tunnel: true,
                    port,
                    status_line: format!(
                        "Tunnel unavailable: {CLOUDFLARED_BIN_NAME} not found"
                    ),
                    note_line: format!("Hosting locally on {}", self.lan_display),
                    share_link: Some(self.lan_display.clone()),
                },
                TunnelStatus::Failed(why) => HostStatusSnapshot {
                    active: true,
                    use_tunnel: true,
                    port,
                    status_line: format!("Tunnel failed: {why}"),
                    note_line: format!("Hosting locally on {}", self.lan_display),
                    share_link: Some(self.lan_display.clone()),
                },
            }
        } else {
            let upnp = handle.upnp_status();
            let (note_line, share_link) = match upnp {
                UpnpStatus::Mapped(pub_addr) => (
                    format!("UPnP mapped {pub_addr} ({DIRECT_HOST_NOTE})"),
                    Some(pub_addr.to_string()),
                ),
                _ => (DIRECT_HOST_NOTE.to_owned(), Some(self.lan_display.clone())),
            };
            HostStatusSnapshot {
                active: true,
                use_tunnel: false,
                port,
                status_line: format!("Hosting on {}", self.lan_display),
                note_line,
                share_link,
            }
        }
    }
}

impl Default for HostManager {
    fn default() -> Self {
        Self::new()
    }
}

fn format_lan_endpoint(addrs: (Option<IpAddr>, Option<IpAddr>), port: u16) -> String {
    match addrs {
        (Some(v4), _) => format!("{v4}:{port}"),
        (None, Some(v6)) => format!("[{v6}]:{port}"),
        (None, None) => format!("127.0.0.1:{port}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn resolves_cloudflared_from_data_dir_then_larp_bin() {
        let dir = tempdir().expect("tempdir");
        let larp_root = dir.path().join("LarpCity");
        let dll_path = larp_root.join("mods").join("GotTwoApplesMP.dll");
        let paths = MpPaths::from_dll_path_with_larp_root(dll_path, Some(larp_root.clone()));

        assert_eq!(resolve_cloudflared_path(&paths), None);

        // Fallback location: <LarpRoot>\bin\GotTwoApples\cloudflared.exe
        let bin_cfd = larp_root
            .join("bin")
            .join("GotTwoApples")
            .join(CLOUDFLARED_BIN_NAME);
        std::fs::create_dir_all(bin_cfd.parent().unwrap()).unwrap();
        std::fs::write(&bin_cfd, b"bin").unwrap();
        assert_eq!(resolve_cloudflared_path(&paths), Some(bin_cfd));

        // Primary location takes priority: <data dir>\cloudflared.exe
        let data_cfd = paths.data_dir.join(CLOUDFLARED_BIN_NAME);
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        std::fs::write(&data_cfd, b"data").unwrap();
        assert_eq!(resolve_cloudflared_path(&paths), Some(data_cfd));
    }

    #[test]
    fn idle_snapshot_shows_direct_host_note_when_tunnel_off() {
        let idle = HostStatusSnapshot::idle(false);
        assert!(!idle.active);
        assert!(idle.note_line.contains("public IP"));
        assert!(idle.note_line.contains("UPnP"));
        assert!(idle.share_link.is_none());
    }
}
