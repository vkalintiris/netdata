// SPDX-License-Identifier: GPL-3.0-or-later
//! Why the daemon exits (`libnetdata/exit`).

use std::fs;
use std::ops::{BitOr, BitOrAssign};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A set of exit reasons. In the status file it is an array of names.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct ExitReason(u32);

macro_rules! reasons {
    ($($ident:ident = $bit:literal, $name:literal;)*) => {
        impl ExitReason {
            $(pub const $ident: ExitReason = ExitReason(1 << $bit);)*
        }

        const NAMES: &[(ExitReason, &str)] = &[$((ExitReason::$ident, $name)),*];
    };
}

reasons! {
    SIGBUS = 0, "signal-bus-error";
    SIGSEGV = 1, "signal-segmentation-fault";
    SIGFPE = 2, "signal-floating-point-exception";
    SIGILL = 3, "signal-illegal-instruction";
    SIGABRT = 4, "signal-abort";
    SIGSYS = 5, "signal-bad-system-call";
    SIGXCPU = 6, "signal-cpu-time-limit-exceeded";
    SIGXFSZ = 7, "signal-file-size-limit-exceeded";
    OUT_OF_MEMORY = 8, "out-of-memory";
    ALREADY_RUNNING = 9, "already-running";
    FATAL = 10, "fatal";
    API_QUIT = 11, "api-quit";
    CMD_EXIT = 12, "cmd-exit";
    SIGQUIT = 13, "signal-quit";
    SIGTERM = 14, "signal-terminate";
    SIGINT = 15, "signal-interrupt";
    SERVICE_STOP = 16, "service-stop";
    SYSTEM_SHUTDOWN = 17, "system-shutdown";
    UPDATE = 18, "update";
    SHUTDOWN_TIMEOUT = 19, "shutdown-timeout";
}

impl ExitReason {
    pub const NONE: ExitReason = ExitReason(0);

    pub(crate) const NORMAL: ExitReason = ExitReason(
        Self::SIGINT.0
            | Self::SIGTERM.0
            | Self::SIGQUIT.0
            | Self::API_QUIT.0
            | Self::CMD_EXIT.0
            | Self::SERVICE_STOP.0
            | Self::SYSTEM_SHUTDOWN.0
            | Self::UPDATE.0,
    );

    /// SIGABRT is not here: it is abnormal, but a fatal error raises it too.
    pub(crate) const DEADLY_SIGNAL: ExitReason = ExitReason(
        Self::SIGBUS.0
            | Self::SIGSEGV.0
            | Self::SIGFPE.0
            | Self::SIGILL.0
            | Self::SIGSYS.0
            | Self::SIGXCPU.0
            | Self::SIGXFSZ.0,
    );

    pub(crate) const ABNORMAL: ExitReason = ExitReason(
        Self::DEADLY_SIGNAL.0
            | Self::SIGABRT.0
            | Self::FATAL.0
            | Self::ALREADY_RUNNING.0
            | Self::OUT_OF_MEMORY.0
            | Self::SHUTDOWN_TIMEOUT.0,
    );

    /// Any of the bits of `other`.
    pub(crate) fn intersects(self, other: ExitReason) -> bool {
        self.0 & other.0 != 0
    }

    pub(crate) fn is_none(self) -> bool {
        self.0 == 0
    }

    /// No abnormal reason, and either nothing or a normal one.
    pub fn is_normal(self) -> bool {
        (self.is_none() || self.intersects(Self::NORMAL)) && !self.intersects(Self::ABNORMAL)
    }

    /// Does not allocate.
    pub fn names(self) -> impl Iterator<Item = &'static str> {
        NAMES
            .iter()
            .filter(move |(r, _)| self.intersects(*r))
            .map(|(_, n)| *n)
    }
}

impl BitOr for ExitReason {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for ExitReason {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl Serialize for ExitReason {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.names())
    }
}

impl<'de> Deserialize<'de> for ExitReason {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let names = Vec::<String>::deserialize(d)?;
        Ok(NAMES
            .iter()
            .filter(|(_, n)| names.iter().any(|name| name == n))
            .fold(Self::NONE, |all, (r, _)| all | *r))
    }
}

/// The files whose presence means the system is shutting down.
pub const SHUTDOWN_MARKERS: [&str; 3] = ["/etc/nologin", "/etc/halt", "/run/nologin"];

fn size_and_mtime(path: &Path) -> Option<(u64, i64)> {
    fs::metadata(path).ok().map(|m| (m.size(), m.mtime()))
}

/// The exit reasons of this run. [`ExitTracker::get`] and [`ExitTracker::add`] are async-signal-safe.
#[derive(Debug)]
pub struct ExitTracker {
    reasons: AtomicU32,
    markers: Vec<PathBuf>,
    binary: Option<(PathBuf, (u64, i64))>,
}

impl ExitTracker {
    /// `binary` is the running executable: a change of it at exit time means the daemon is being updated.
    /// `markers` are normally [`SHUTDOWN_MARKERS`].
    pub fn new(binary: Option<&Path>, markers: &[impl AsRef<Path>]) -> Self {
        Self {
            reasons: AtomicU32::new(0),
            markers: markers.iter().map(|p| p.as_ref().to_path_buf()).collect(),
            binary: binary.and_then(|p| Some((p.to_path_buf(), size_and_mtime(p)?))),
        }
    }

    pub fn get(&self) -> ExitReason {
        ExitReason(self.reasons.load(Ordering::Relaxed))
    }

    pub fn add(&self, reason: ExitReason) {
        self.reasons.fetch_or(reason.0, Ordering::Relaxed);
    }

    /// Adds a reason; the first one also detects a system shutdown and an update. It reads the filesystem, so it
    /// is not for signal handlers.
    pub fn set(&self, mut reason: ExitReason) {
        if self.get().is_none() {
            if self.markers.iter().any(|p| p.exists()) {
                reason |= ExitReason::SYSTEM_SHUTDOWN;
            }
            if let Some((path, before)) = &self.binary
                && size_and_mtime(path).is_some_and(|now| now != *before)
            {
                reason |= ExitReason::UPDATE;
            }
        }
        self.add(reason);
    }
}
