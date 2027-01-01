// SPDX-License-Identifier: GPL-3.0-or-later
//! The journal and syslog: sockets that take one datagram for each line. On macOS, lines for the usual socket of syslog go
//! to a function of the system instead.

#[cfg(target_os = "macos")]
use std::ffi::CString;
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::FileTypeExt as _;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use nd_text::datetime;
use nix::sys::socket::{MsgFlags, send};

use super::memfd::send_memfd;
use crate::config::Config;
use crate::field::{Field, Record, Value};
use crate::format;
use crate::queue::STALL;
use crate::types::{Facility, Priority, Source};

/// A service of the system that takes logs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Service {
    Journal,
    Syslog,
}

impl Service {
    /// The names that an output may have in netdata.conf.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "journal" => Some(Self::Journal),
            "syslog" => Some(Self::Syslog),
            _ => None,
        }
    }

    /// The method that plugins are told.
    pub(crate) fn plugin_method(self, _connection: Option<&Connection>) -> &'static str {
        match self {
            Self::Journal => "journal",
            Self::Syslog => "syslog",
        }
    }
}

/// An open way to a service.
pub(crate) enum Connection {
    Journal(Datagrams),
    Syslog {
        socket: Datagrams,
        facility: Facility,
        program: String,
    },
    /// The log of macOS, which gets the name of the program from the system.
    #[cfg(target_os = "macos")]
    Unified(Facility),
}

impl Connection {
    /// `None` when there is no such service: the lines go to stderr.
    pub(crate) fn open(
        service: Service,
        config: &Config,
        program: &str,
        _errors: &mut Vec<String>,
    ) -> Option<Self> {
        let settings = &config.settings;
        match service {
            Service::Journal => {
                find_journal(&settings.host_prefix, settings.journal_socket.as_deref())
                    .map(Self::Journal)
            }
            #[cfg(target_os = "macos")]
            Service::Syslog if settings.syslog_socket == Path::new(super::SYSLOG_SOCKET) => {
                Some(Self::Unified(config.facility))
            }
            Service::Syslog => Some(Self::Syslog {
                socket: Datagrams::connect(&settings.syslog_socket).ok()?,
                facility: config.facility,
                program: program.to_owned(),
            }),
        }
    }

    /// `false` when the service did not take the line.
    pub(crate) fn write(
        &self,
        _source: Source,
        priority: Priority,
        record: &Record,
        _deadline: Instant,
    ) -> bool {
        match self {
            Self::Journal(socket) => socket.send(&journal(record), true),
            Self::Syslog {
                socket,
                facility,
                program,
            } => {
                let logged = match record.get(Field::Time) {
                    Some(Value::Unsigned(time)) => *time,
                    _ => nd_base::now_us(),
                };
                let mut message = format!(
                    "<{}>{} {program}[{}]: ",
                    code(*facility, priority),
                    syslog_date(logged),
                    std::process::id()
                )
                .into_bytes();
                message.extend(format::logfmt(record));
                socket.send(&message, false)
            }
            #[cfg(target_os = "macos")]
            Self::Unified(facility) => {
                // no value of `logfmt` has a zero in it
                let Ok(line) = CString::new(format::logfmt(record)) else {
                    return false;
                };
                nd_sys::macos::syslog(code(*facility, priority), &line);
                true
            }
        }
    }

    /// For a finished line of a plugin, of which `record` makes a record. No service takes one here: it goes to stderr,
    /// which is the journal or a log already.
    pub(crate) fn write_line(
        &self,
        _record: impl FnOnce() -> Record,
        _line: &[u8],
        _deadline: Instant,
    ) -> bool {
        false
    }

    /// The variable that leads plugins to the same place.
    pub(crate) fn variable(&self) -> Option<(&'static str, String)> {
        match self {
            Self::Journal(socket) => Some((
                "NETDATA_SYSTEMD_JOURNAL_PATH",
                socket.path.display().to_string(),
            )),
            Self::Syslog { .. } => None,
            #[cfg(target_os = "macos")]
            Self::Unified(_) => None,
        }
    }
}

/// The facility and the priority in one number, as syslog takes them.
fn code(facility: Facility, priority: Priority) -> i32 {
    i32::from(facility.code()) * 8 + i32::from(priority.number())
}

/// The longest datagram that is tried, in bytes.
#[cfg(target_os = "macos")]
const LONGEST: usize = 1 << 16;

pub(crate) struct Datagrams {
    socket: UnixDatagram,
    path: PathBuf,
    stalled: AtomicBool,
}

impl Datagrams {
    fn connect(path: &Path) -> io::Result<Self> {
        let socket = UnixDatagram::unbound()?;
        socket.connect(path)?;
        socket.set_write_timeout(Some(STALL))?;
        // without it macOS refuses a line of more than 2 KiB
        #[cfg(target_os = "macos")]
        nix::sys::socket::setsockopt(&socket, nix::sys::socket::sockopt::SndBuf, &LONGEST)?;
        Ok(Self {
            socket,
            path: path.to_path_buf(),
            stalled: AtomicBool::new(false),
        })
    }

    fn try_send(&self, data: &[u8], large_in_memfd: bool) -> io::Result<()> {
        let wait = !self.stalled.load(Ordering::Relaxed);
        match send_datagram(&self.socket, data, wait) {
            Err(e) if large_in_memfd && e.raw_os_error() == Some(libc::EMSGSIZE) => {
                send_memfd(&self.socket, data, wait)
            }
            other => other,
        }
    }

    /// False when the message did not get through.
    fn send(&self, data: &[u8], large_in_memfd: bool) -> bool {
        let mut result = self.try_send(data, large_in_memfd);
        // the receiver was restarted
        if result.as_ref().is_err_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotConnected
            )
        }) && self.socket.connect(&self.path).is_ok()
        {
            result = self.try_send(data, large_in_memfd);
        }
        let stalled = result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock);
        self.stalled.store(stalled, Ordering::Relaxed);
        result.is_ok()
    }
}

/// The journal of the `netdata` namespace wins over the default one, and the host's over the container's.
fn find_journal(host_prefix: &str, wanted: Option<&Path>) -> Option<Datagrams> {
    let is_socket = |p: &Path| p.metadata().is_ok_and(|m| m.file_type().is_socket());
    let mut prefixes = vec![""];
    if !host_prefix.is_empty() {
        prefixes.insert(0, host_prefix);
    }
    let searched = prefixes.iter().flat_map(|prefix| {
        ["journal.netdata", "journal"]
            .map(|dir| PathBuf::from(format!("{prefix}/run/systemd/{dir}/socket")))
    });
    wanted
        .map(Path::to_path_buf)
        .into_iter()
        .chain(searched)
        .filter(|p| is_socket(p))
        .find_map(|p| Datagrams::connect(&p).ok())
}

/// Sends one datagram. With `wait` false, a full socket fails at once.
fn send_datagram(socket: &UnixDatagram, data: &[u8], wait: bool) -> io::Result<()> {
    send(socket.as_raw_fd(), data, flags(wait))?;
    Ok(())
}

pub(super) fn flags(wait: bool) -> MsgFlags {
    // `nix` does not have it for macOS
    let flags = MsgFlags::from_bits_retain(libc::MSG_NOSIGNAL);
    if wait {
        flags
    } else {
        flags | MsgFlags::MSG_DONTWAIT
    }
}

/// The native protocol of the journal.
fn journal(record: &Record) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    let mut text = Vec::new();
    for (key, value) in record.iter() {
        let Some(name) = key.journal else { continue };
        text.clear();
        format::raw(&mut text, value);
        out.extend_from_slice(name.as_bytes());
        if text.contains(&b'\n') {
            // a value with newlines is sent with its length
            out.push(b'\n');
            out.extend_from_slice(&(text.len() as u64).to_le_bytes());
        } else {
            out.push(b'=');
        }
        out.extend_from_slice(&text);
        out.push(b'\n');
    }
    out
}

/// `Mmm dd hh:mm:ss` in local time, the date of a syslog message.
fn syslog_date(usec: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let iso = datetime::rfc3339(usec, 0, false);
    let part = |range| iso.get(range).unwrap_or_default();
    let month = part(5..7)
        .parse::<usize>()
        .ok()
        .and_then(|m| MONTHS.get(m.checked_sub(1)?))
        .unwrap_or(&"Jan");
    let day: u32 = part(8..10).parse().unwrap_or(1);
    format!("{month} {day:>2} {}", part(11..19))
}
