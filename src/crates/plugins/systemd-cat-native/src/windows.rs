// SPDX-License-Identifier: GPL-3.0-or-later
//! What the program asks of Windows; `unix.rs` has the same names.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read as _};
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::Duration;

use nd_text::uuid::{parse, unparse_lower_compact};

use crate::complain;
use crate::input::Lines;

/// What the help says about this system.
pub(crate) const HELP_NOTE: &str = "
ON WINDOWS

There is no systemd journal here: give --url, or --log-as-netdata, which writes to the event log of Windows.
Paths like /etc/... are below the directory of the installation, and /c/... is on drive C:.
";

/// How much one read may take, and how many reads may wait to be taken.
const CHUNK: usize = 64 * 1024;
const WAITING: usize = 4;

/// The standard input, read with a limit on the wait. A pipe of Windows cannot be waited for with one, so a thread
/// reads it. The thread starts with the first read and ends with the input, or with the process.
pub(crate) struct Stdin {
    chunks: Option<Receiver<io::Result<Vec<u8>>>>,
    /// What has come and does not fit in the room of the caller yet.
    rest: Vec<u8>,
}

fn read_all(chunks: &SyncSender<io::Result<Vec<u8>>>) {
    let mut input = io::stdin().lock();
    loop {
        let mut chunk = vec![0; CHUNK];
        let read = match input.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => {
                chunk.truncate(n);
                Ok(chunk)
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => Err(e),
        };
        let failed = read.is_err();
        if chunks.send(read).is_err() || failed {
            return;
        }
    }
}

impl Stdin {
    pub(crate) fn new() -> Self {
        Self {
            chunks: None,
            rest: Vec::new(),
        }
    }

    /// Reads into `room`, waiting at most `idle`, or for as long as it takes. `None` when nothing came in time,
    /// `Some(0)` at the end.
    pub(crate) fn read_within(
        &mut self,
        room: &mut [u8],
        idle: Option<Duration>,
    ) -> io::Result<Option<usize>> {
        if self.rest.is_empty() {
            let chunks = match &mut self.chunks {
                Some(chunks) => chunks,
                none => {
                    let (sender, receiver) = sync_channel(WAITING);
                    std::thread::Builder::new()
                        .name("stdin".to_owned())
                        .spawn(move || read_all(&sender))?;
                    none.insert(receiver)
                }
            };
            let next = match idle {
                Some(idle) => chunks.recv_timeout(idle),
                None => chunks.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match next {
                Ok(chunk) => self.rest = chunk?,
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => return Ok(Some(0)),
            }
        }
        let n = self.rest.len().min(room.len());
        for (to, from) in room.iter_mut().zip(self.rest.drain(..n)) {
            *to = from;
        }
        Ok(Some(n))
    }
}

/// What a line says: lines end with `\r\n` there, as `cmd.exe` and PowerShell write them. With the `\r` kept, the empty
/// line that ends an entry would not be one.
pub(crate) fn text_of_line(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Scripts give numbers of Unix in `ERRNO`, whose words Windows does not have; those of Windows would be wrong.
pub(crate) fn errno_description(_errno: i32) -> Option<String> {
    None
}

/// The value of `--name=value`, when `argument` is that option.
pub(crate) fn value_of(argument: &OsStr, name: &str) -> Option<OsString> {
    let argument: Vec<u16> = argument.encode_wide().collect();
    let name: Vec<u16> = name.encode_utf16().collect();
    argument
        .strip_prefix(name.as_slice())
        .map(OsString::from_wide)
}

/// A path of the command line as the system takes it: `/etc/x` is below the directory of the installation, `/c/x` is
/// `C:\x`.
pub(crate) fn file_path(path: &OsStr) -> PathBuf {
    nd_config::path_of_argument(Path::new(path))
}

/// There is no journal of this host.
pub(crate) fn run_local(_: &mut Lines, _: &Path, _: &[u8], _: bool) -> bool {
    complain!(
        "There is no systemd journal on Windows. Use --url=URL to send to a systemd-journal-remote, or \
         --log-as-netdata to log as Netdata does."
    );
    false
}

pub(crate) const MACHINE_ID_FROM: &str = "the registry (MachineGuid)";
pub(crate) const BOOT_ID_FROM: &str = "the system";

pub(crate) fn machine_id() -> Option<String> {
    let id = nd_sys::machine_id().find_map(|text| parse(text.trim()))?;
    Some(unparse_lower_compact(&id))
}

pub(crate) fn boot_id() -> Option<String> {
    nd_sys::boot_id().map(|id| unparse_lower_compact(&id))
}

/// The DNS name of the computer, else its NetBIOS name.
pub(crate) fn hostname() -> io::Result<OsString> {
    let key = r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters";
    match nd_sys::windows::registry::text(key, "Hostname") {
        Ok(name) if !name.is_empty() => Ok(name.into()),
        _ => std::env::var_os("COMPUTERNAME").ok_or_else(|| io::ErrorKind::NotFound.into()),
    }
}

/// Microseconds since the machine started.
pub(crate) fn monotonic_us() -> u64 {
    u64::try_from(nd_sys::since_boot().as_micros()).unwrap_or(u64::MAX)
}
