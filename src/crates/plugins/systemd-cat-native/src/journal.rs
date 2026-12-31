// SPDX-License-Identifier: GPL-3.0-or-later
//! The socket of `systemd-journald`: where it is, and how one entry is sent to it.
//!
//! The logger of the daemon (`nd-log`) does the same with private code; both should come to one place.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, IoSlice, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{FileTypeExt as _, OpenOptionsExt as _};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nix::sys::socket::{ControlMessage, MsgFlags, sendmsg};

/// The socket of the default journal, or of a namespace, under `prefix`.
pub(crate) fn socket_path(prefix: impl AsRef<OsStr>, namespace: Option<&OsStr>) -> PathBuf {
    let mut path = prefix.as_ref().to_os_string();
    path.push("/run/systemd/journal");
    if let Some(namespace) = namespace {
        path.push(".");
        path.push(namespace);
    }
    path.push("/socket");
    path.into()
}

/// The socket that Netdata would log to: `wanted` when it is one, else the journal of the `netdata` namespace or
/// the default one, those of the host before those of the container.
pub(crate) fn find(wanted: Option<&Path>, host_prefix: &OsStr) -> Option<Socket> {
    let mut prefixes = vec![host_prefix];
    if !host_prefix.is_empty() {
        prefixes.push(OsStr::new(""));
    }
    let searched = prefixes.into_iter().flat_map(|prefix| {
        [Some(OsStr::new("netdata")), None].map(|namespace| socket_path(prefix, namespace))
    });
    wanted
        .map(Path::to_path_buf)
        .into_iter()
        .chain(searched)
        .find_map(|path| Socket::connect(&path).ok())
}

/// How long a journal may take nothing before the program gives up. A busy one on a slow disk stalls for seconds,
/// and a line given up on is lost, so this is long; it only keeps a script from hanging for ever.
const PATIENCE: Duration = Duration::from_secs(60);

pub(crate) struct Socket {
    socket: UnixDatagram,
    path: PathBuf,
}

impl Socket {
    pub(crate) fn connect(path: &Path) -> io::Result<Self> {
        if !path.metadata()?.file_type().is_socket() {
            return Err(io::Error::other("not a socket"));
        }
        let socket = UnixDatagram::unbound()?;
        socket.connect(path)?;
        socket.set_write_timeout(Some(PATIENCE))?;
        Ok(Self {
            socket,
            path: path.to_path_buf(),
        })
    }

    /// Sends one entry, waiting for the journal to take it, for [`PATIENCE`] at most.
    pub(crate) fn send(&self, entry: &[u8]) -> io::Result<()> {
        match self.send_datagram(entry) {
            // the journal was restarted while the input was still coming
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotConnected
                ) =>
            {
                self.socket.connect(&self.path)?;
                self.send_datagram(entry)
            }
            other => other,
        }
    }

    fn send_datagram(&self, entry: &[u8]) -> io::Result<()> {
        match self.socket.send(entry) {
            Err(e) if e.raw_os_error() == Some(nix::errno::Errno::EMSGSIZE as i32) => {
                self.send_in_file(entry)
            }
            other => other.map(drop),
        }
    }

    /// What does not fit in a datagram goes in a file, whose descriptor is sent instead.
    fn send_in_file(&self, entry: &[u8]) -> io::Result<()> {
        // the journal takes a sealed memory file, or one without a name in a few directories, which is what is left
        // on a kernel without memory files
        let file = match memory_file(entry) {
            Ok(file) => file,
            Err(_) => unnamed_file(entry, &["/dev/shm", "/tmp"])?,
        };
        let fds = [file.as_raw_fd()];
        let empty: [IoSlice<'_>; 0] = [];
        sendmsg::<()>(
            self.socket.as_raw_fd(),
            &empty,
            &[ControlMessage::ScmRights(&fds)],
            MsgFlags::MSG_NOSIGNAL,
            None,
        )?;
        Ok(())
    }
}

/// A memory file with `data`, that nothing can change any more. `rustix` makes the system call itself: the
/// function of glibc is newer than the oldest systems that Netdata runs on.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn memory_file(data: &[u8]) -> io::Result<File> {
    use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};

    let flags = MemfdFlags::ALLOW_SEALING | MemfdFlags::CLOEXEC;
    let mut file = File::from(memfd_create("journald", flags)?);
    file.write_all(data)?;
    fcntl_add_seals(
        &file,
        // journald before version 255 takes no file that could still be sealed further
        SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE,
    )?;
    Ok(file)
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
fn memory_file(_data: &[u8]) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

/// A file with `data` whose name is already removed, in the first of `directories` that takes it.
fn unnamed_file(data: &[u8], directories: &[&str]) -> io::Result<File> {
    let mut failure = io::Error::from(io::ErrorKind::NotFound);
    for directory in directories {
        let name = format!("journal.{}", uuid::Uuid::new_v4().simple());
        let path = Path::new(directory).join(name);
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path);
        match opened {
            Ok(mut file) => {
                std::fs::remove_file(&path)?;
                file.write_all(data)?;
                return Ok(file);
            }
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Seek as _};

    use super::*;

    #[test]
    fn a_file_without_a_name_holds_the_entry() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("none");
        let usable = directory.path().to_str().unwrap();
        let mut file = unnamed_file(b"MESSAGE=x\n", &[missing.to_str().unwrap(), usable]).unwrap();
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        let mut content = Vec::new();
        file.rewind().unwrap();
        file.read_to_end(&mut content).unwrap();
        assert_eq!(content, b"MESSAGE=x\n");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_memory_file_is_sealed_for_good() {
        use rustix::fs::{SealFlags, fcntl_get_seals};

        let file = memory_file(b"MESSAGE=x\n").unwrap();
        let seals = SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE;
        assert_eq!(fcntl_get_seals(&file).unwrap(), seals);
    }

    #[test]
    fn a_journal_that_does_not_read_ends_the_wait() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("journal");
        let _unread = UnixDatagram::bind(&path).unwrap();
        let journal = Socket::connect(&path).unwrap();
        assert_eq!(journal.socket.write_timeout().unwrap(), Some(PATIENCE));
        journal
            .socket
            .set_write_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let failure = (0..100_000)
            .find_map(|_| journal.send(b"MESSAGE=x\n").err())
            .unwrap();
        // FreeBSD does not wait for a full datagram socket: it refuses at once.
        if cfg!(target_os = "freebsd") {
            assert_eq!(
                failure.raw_os_error(),
                Some(nix::errno::Errno::ENOBUFS as i32)
            );
        } else {
            assert_eq!(failure.kind(), io::ErrorKind::WouldBlock);
        }
    }

    #[test]
    fn the_namespace_of_netdata_and_the_host_come_first() {
        let root = tempfile::tempdir().unwrap();
        let host = root.path().join("host");
        let bind = |namespace: Option<&str>| {
            let path = socket_path(&host, namespace.map(OsStr::new));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            UnixDatagram::bind(path).unwrap()
        };
        let _default = bind(None);
        let path = |wanted: Option<&Path>| find(wanted, host.as_os_str()).unwrap().path;
        assert_eq!(path(None), socket_path(&host, None));
        let _netdata = bind(Some("netdata"));
        assert_eq!(path(None), socket_path(&host, Some(OsStr::new("netdata"))));
        let wanted = root.path().join("wanted");
        let _wanted = UnixDatagram::bind(&wanted).unwrap();
        assert_eq!(path(Some(&wanted)), wanted);
    }
}
