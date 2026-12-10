// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-file-I/O logging facade for `gottwoapples-mp-server`.
//!
//! All server log lines are forwarded to the standard [`log`] crate and, when configured,
//! to an in-process callback supplied by the host (e.g. the MP DLL's async log ring or the
//! standalone executable's stdout printer). No file is ever opened per log line.

use std::fmt;
use std::sync::Arc;

/// Severity level passed to an optional [`LogCallback`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

impl LogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }
}

/// Callback invoked for every server log message when configured on [`crate::Config`].
pub type LogCallback = Arc<dyn Fn(LogLevel, &str) + Send + Sync>;

/// Lightweight cloneable logger that writes to [`log`] and an optional callback.
#[derive(Clone, Default)]
pub struct Logger {
    callback: Option<LogCallback>,
}

impl Logger {
    /// Creates a logger that forwards solely to the [`log`] facade.
    pub fn new() -> Self {
        Self { callback: None }
    }

    /// Creates a logger that forwards to both the [`log`] facade and `cb`.
    pub fn with_callback(cb: impl Fn(LogLevel, &str) + Send + Sync + 'static) -> Self {
        Self { callback: Some(Arc::new(cb)) }
    }

    /// Creates a logger from a pre-wrapped [`LogCallback`].
    pub fn from_arc(cb: LogCallback) -> Self {
        Self { callback: Some(cb) }
    }

    /// Emits a log line at `level`.
    pub fn emit(&self, level: LogLevel, msg: &str) {
        match level {
            LogLevel::Error => log::error!(target: "gottwoapples_mp_server", "{msg}"),
            LogLevel::Warn => log::warn!(target: "gottwoapples_mp_server", "{msg}"),
            LogLevel::Info => log::info!(target: "gottwoapples_mp_server", "{msg}"),
            LogLevel::Debug => log::debug!(target: "gottwoapples_mp_server", "{msg}"),
        }
        if let Some(cb) = &self.callback {
            cb(level, msg);
        }
    }

    pub fn error(&self, msg: impl AsRef<str>) {
        self.emit(LogLevel::Error, msg.as_ref());
    }

    pub fn warn(&self, msg: impl AsRef<str>) {
        self.emit(LogLevel::Warn, msg.as_ref());
    }

    pub fn info(&self, msg: impl AsRef<str>) {
        self.emit(LogLevel::Info, msg.as_ref());
    }

    pub fn debug(&self, msg: impl AsRef<str>) {
        self.emit(LogLevel::Debug, msg.as_ref());
    }
}

impl fmt::Debug for Logger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Logger")
            .field("has_callback", &self.callback.is_some())
            .finish()
    }
}
