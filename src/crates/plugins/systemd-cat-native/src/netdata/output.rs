// SPDX-License-Identifier: GPL-3.0-or-later
//! The destination that the environment of Netdata names.

use std::ffi::OsString;
use std::io::Write as _;
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;

use nd_text::datetime::rfc3339;

use super::Record;
use super::fields::Priority;
use super::format;
use crate::{complain, journal};

#[derive(Clone, Copy)]
pub(super) enum Format {
    Logfmt,
    Json,
}

pub(super) enum Output {
    Journal(journal::Socket, Format),
    Syslog {
        socket: UnixDatagram,
        facility: u8,
        format: Format,
    },
    Stderr(Format),
}

/// Whether stderr is the stream that systemd connected to the journal, as `JOURNAL_STREAM` says.
fn stderr_is_journal(stream: Option<&str>) -> bool {
    let Some((device, inode)) = stream.and_then(|s| s.split_once(':')) else {
        return false;
    };
    let Ok(stderr) = nix::sys::stat::fstat(std::io::stderr().as_fd()) else {
        return false;
    };
    device.parse() == Ok(stderr.st_dev) && inode.parse() == Ok(stderr.st_ino)
}

fn facility(name: &str) -> u8 {
    const NAMES: [&str; 12] = [
        "kern", "user", "mail", "daemon", "auth", "syslog", "lpr", "news", "uucp", "cron",
        "authpriv", "ftp",
    ];
    if name == "security" {
        return 4;
    }
    if let Some(at) = NAMES.iter().position(|n| *n == name) {
        return at as u8;
    }
    match name
        .strip_prefix("local")
        .and_then(|n| n.parse::<u8>().ok())
    {
        Some(n @ 0..=7) => 16 + n,
        // daemon
        _ => 3,
    }
}

impl Output {
    pub(super) fn from_environment() -> Self {
        let format = match super::var("NETDATA_LOG_FORMAT").as_deref() {
            Some("json") => Format::Json,
            _ => Format::Logfmt,
        };
        let method = super::var("NETDATA_LOG_METHOD");
        let journal = match method.as_deref() {
            Some("journal") => true,
            None | Some("stderr" | "syslog") => false,
            Some(_) => stderr_is_journal(super::var("JOURNAL_STREAM").as_deref()),
        };
        if journal {
            let wanted = std::env::var_os("NETDATA_SYSTEMD_JOURNAL_PATH").map(PathBuf::from);
            let prefix: OsString = std::env::var_os("NETDATA_HOST_PREFIX").unwrap_or_default();
            if let Some(socket) = journal::find(wanted.as_deref(), &prefix) {
                return Self::Journal(socket, format);
            }
            complain!("Cannot open the journal. Using stderr.");
        } else if method.as_deref() == Some("syslog") {
            match syslog_socket() {
                Ok(socket) => {
                    return Self::Syslog {
                        socket,
                        facility: facility(
                            &super::var("NETDATA_SYSLOG_FACILITY").unwrap_or_default(),
                        ),
                        format,
                    };
                }
                Err(e) => complain!("Cannot open syslog: {e}. Using stderr."),
            }
        }
        Self::Stderr(format)
    }

    /// Writes the record. What the journal or syslog do not take goes to stderr.
    pub(super) fn write(&self, record: &Record, priority: Priority) {
        let text = |format: Format| match format {
            Format::Logfmt => format::logfmt(record),
            Format::Json => format::json(record),
        };
        let format = match self {
            Self::Journal(socket, format) => {
                if socket.send(&format::journal(record)).is_ok() {
                    return;
                }
                *format
            }
            Self::Syslog {
                socket,
                facility,
                format,
            } => {
                let mut message = syslog_head(*facility, priority);
                message.extend(text(*format));
                if socket.send(&message).is_ok() {
                    return;
                }
                *format
            }
            Self::Stderr(format) => *format,
        };
        let mut line = text(format);
        line.push(b'\n');
        // one write, so that lines of concurrent scripts do not mix
        let _ = std::io::stderr().write_all(&line);
    }
}

fn syslog_socket() -> std::io::Result<UnixDatagram> {
    let socket = UnixDatagram::unbound()?;
    if cfg!(target_os = "macos") {
        socket.connect("/var/run/syslog")?;
        // without it macOS refuses a message of more than 2 KiB
        nix::sys::socket::setsockopt(&socket, nix::sys::socket::sockopt::SndBuf, &(1 << 16))?;
    } else {
        socket.connect("/dev/log")?;
    }
    Ok(socket)
}

/// `<priority>Mmm dd hh:mm:ss name[pid]: `, the start of a message of the local syslog.
fn syslog_head(facility: u8, priority: Priority) -> Vec<u8> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
    let iso = rfc3339(now, 0, false);
    let part = |range| iso.get(range).unwrap_or_default();
    let month = part(5..7)
        .parse::<usize>()
        .ok()
        .and_then(|m| MONTHS.get(m.checked_sub(1)?))
        .unwrap_or(&"Jan");
    let day: u32 = part(8..10).parse().unwrap_or(1);
    format!(
        "<{}>{month} {day:>2} {} systemd-cat-native[{}]: ",
        u32::from(facility) * 8 + u32::from(priority.number()),
        part(11..19),
        std::process::id()
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facilities_and_the_head_of_a_syslog_message() {
        assert_eq!(facility("daemon"), 3);
        assert_eq!(facility("local7"), 23);
        assert_eq!(facility("?"), 3);
        let head = String::from_utf8(syslog_head(3, Priority::Error)).unwrap();
        assert!(head.starts_with("<27>") && head.ends_with("]: "), "{head}");
    }
}
