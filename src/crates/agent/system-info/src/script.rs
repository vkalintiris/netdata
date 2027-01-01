// SPDX-License-Identifier: GPL-3.0-or-later
//! What the detection of the system answers at startup, as the `name=value` lines of `system-info.sh`, and how it can
//! fail. On Unix the script is run; Windows is asked itself.

use std::process::ExitStatus;
use std::time::Duration;

use crate::info::{SystemField, SystemInfo};

/// How long the script may run.
pub const SCRIPT_TIMEOUT: Duration = Duration::from_secs(30);
/// The output must be shorter than this.
pub const SCRIPT_OUTPUT_MAX: usize = 64 * 1024;

#[derive(Debug)]
pub enum ScriptError {
    Spawn(std::io::Error),
    Io(std::io::Error),
    Deadline,
    TooLong,
    Nul,
    Failed(ExitStatus),
    /// A runtime answer that is not one whole, well formed response.
    Malformed,
    /// A startup answer without a single known value.
    NothingApplied,
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(e) => write!(f, "unable to spawn script: {e}"),
            Self::Io(e) => write!(f, "reading script output failed: {e}"),
            Self::Deadline => f.write_str("execution deadline exceeded"),
            Self::TooLong => f.write_str("script output reached the 64 KiB limit"),
            Self::Nul => f.write_str("script output contains a NUL byte"),
            Self::Failed(status) => write!(f, "script exited unsuccessfully ({status})"),
            Self::Malformed => f.write_str("malformed or incomplete runtime response"),
            Self::NothingApplied => f.write_str("the startup response has no known value"),
        }
    }
}

impl std::error::Error for ScriptError {}

/// What a startup answer did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StartupAnswer {
    /// The known names and their values, which the daemon exports to the environment of its plugins and scripts.
    pub applied: Vec<(String, String)>,
    /// Malformed lines and unknown names.
    pub discarded: usize,
}

impl SystemInfo {
    /// Takes the `name=value` lines of a startup answer (`system_info_parse_startup()`).
    pub fn apply_startup(&mut self, output: &[u8]) -> StartupAnswer {
        let mut answer = StartupAnswer::default();
        for line in output.split(|&c| c == b'\n') {
            let mut parts = line.splitn(2, |&c| c == b'=');
            let (name, Some(value)) = (parts.next().unwrap_or_default(), parts.next()) else {
                answer.discarded += usize::from(!line.is_empty());
                continue;
            };
            let value = value.split(|&c| c == b'\r').next().unwrap_or_default();
            if name.is_empty() {
                answer.discarded += 1;
                continue;
            }
            // optional fields are legitimately empty
            if value.is_empty() {
                continue;
            }
            let name = String::from_utf8_lossy(name);
            if self.set_by_name(&name, value) {
                let value = String::from_utf8_lossy(value).into_owned();
                answer.applied.push((name.into_owned(), value));
            } else {
                answer.discarded += 1;
            }
        }

        // a route without a usable interface is the same absence a runtime detection reports
        if self.get(SystemField::NetworkDefaultIface) == Some("unknown")
            && self.get(SystemField::NetworkDefaultIfaceIp) == Some("unknown")
        {
            self.set(SystemField::NetworkDefaultIface, None);
            self.set(SystemField::NetworkDefaultIfaceIp, None);
            self.set(SystemField::NetworkDefaultIfaceDetection, None);
        }
        answer
    }
}

#[cfg(test)]
mod tests;
