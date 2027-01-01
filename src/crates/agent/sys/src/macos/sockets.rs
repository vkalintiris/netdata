// SPDX-License-Identifier: GPL-3.0-or-later
//! The TCP and UDP sockets that processes have open, and what is shown of the process that has one. The kernel gives of
//! the processes of other users only `process`, to root all. What a process is gone with gives an error.

use std::ffi::c_int;
use std::{io, ptr};

use nix::errno::Errno;

use super::{proc, sysctl};
use crate::xnu;
pub use crate::xnu::{OpenSocket, Transport};

/// How often a list that grows meanwhile is asked for again.
const TRIES: usize = 8;
const PROC_ALL_PIDS: u32 = 1;
const PROC_PIDFDSOCKETINFO: c_int = 3;

/// The sockets of one process.
#[derive(Debug, Default)]
pub struct Sockets {
    pub open: Vec<OpenSocket>,
    /// Sockets that the kernel described in a form that is not known.
    pub unknown: usize,
}

/// What the kernel tells of every process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    pub parent: u32,
    /// The effective one.
    pub uid: u32,
    /// At most 31 bytes.
    pub name: String,
    /// Microseconds since the epoch.
    pub started: u64,
}

/// The numbers of all processes, in no particular order.
pub fn pids() -> io::Result<Vec<i32>> {
    let list = |buffer: *mut libc::pid_t, size: usize| {
        let size = c_int::try_from(size).unwrap_or(c_int::MAX);
        // SAFETY: the buffer is null with the size 0, which asks for the size, or has room for `size` bytes
        let filled = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, buffer.cast(), size) };
        match usize::try_from(filled) {
            Ok(filled @ 1..) => Ok(filled),
            _ => Err(io::Error::last_os_error()),
        }
    };
    const ONE: usize = size_of::<libc::pid_t>();
    let mut room = list(ptr::null_mut(), 0)? / ONE;
    for _ in 0..TRIES {
        room += room / 8 + 16;
        let mut pids = vec![0; room];
        let filled = list(pids.as_mut_ptr(), room * ONE)? / ONE;
        // a full buffer may have cut the list
        if filled < room {
            pids.truncate(filled);
            pids.retain(|pid| *pid > 0);
            return Ok(pids);
        }
        room *= 2;
    }
    Err(io::Error::other("the list grows faster than it is read"))
}

/// The sockets of a process. For one of another user it takes root: `PermissionDenied` without.
pub fn of_process(pid: i32) -> io::Result<Sockets> {
    // of a process without open files the kernel gives nothing and no error
    Errno::clear();
    let files: Vec<libc::proc_fdinfo> = proc::list(pid, libc::PROC_PIDLISTFDS, 0)?;
    let mut sockets = Sockets::default();
    for file in files {
        if c_int::try_from(file.proc_fdtype) != Ok(libc::PROX_FDTYPE_SOCKET) {
            continue;
        }
        let mut answer = [0u8; xnu::SOCKET_SIZE];
        // SAFETY: there is room for as many bytes as is said
        let filled = unsafe {
            libc::proc_pidfdinfo(
                pid,
                file.proc_fd,
                PROC_PIDFDSOCKETINFO,
                answer.as_mut_ptr().cast(),
                xnu::SOCKET_SIZE as c_int,
            )
        };
        match usize::try_from(filled) {
            Ok(xnu::SOCKET_SIZE) => sockets.open.extend(xnu::socket(&answer)),
            Ok(1..) => sockets.unknown += 1,
            // too small a buffer; else the descriptor is closed by now
            _ if Errno::last() == Errno::ENOMEM => sockets.unknown += 1,
            _ => {}
        }
    }
    Ok(sockets)
}

/// Also of the processes of others.
pub fn process(pid: i32) -> io::Result<Process> {
    let found: libc::proc_bsdinfo = proc::info(pid, libc::PROC_PIDTBSDINFO, 0)?;
    let mut name = sysctl::text_in(&found.pbi_name);
    if name.is_empty() {
        name = sysctl::text_in(&found.pbi_comm);
    }
    Ok(Process {
        pid,
        parent: found.pbi_ppid,
        uid: found.pbi_uid,
        name: String::from_utf8_lossy(&name).into_owned(),
        started: found
            .pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(found.pbi_start_tvusec),
    })
}

/// The arguments, each with a zero at its end, at most `limit` bytes. Never the environment. Of a process of another user
/// it takes root.
pub fn arguments(pid: i32, limit: usize) -> io::Result<Vec<u8>> {
    // A buffer that is too small gets the end of the memory, which is the environment. None is larger than this.
    let size = sysctl::number(c"kern.argmax").unwrap_or(1 << 20);
    let mut value = vec![0u8; usize::try_from(size).map_err(io::Error::other)?];
    let mut filled = value.len();
    let mut numbers = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: there are three numbers, and room for `filled` bytes. Nothing is set.
    let result = unsafe {
        libc::sysctl(
            numbers.as_mut_ptr(),
            3,
            value.as_mut_ptr().cast(),
            &raw mut filled,
            ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    let value = value.get(..filled).filter(|_| filled < value.len());
    let arguments = value.and_then(|value| xnu::arguments(value, limit));
    arguments.ok_or_else(|| io::Error::other("the arguments of the process are not as expected"))
}

/// The path of the program, which the kernel tells of every process.
pub fn program(pid: i32) -> io::Result<Vec<u8>> {
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: there is room for as many bytes as is said
    let filled = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    match usize::try_from(filled) {
        Ok(filled @ 1..) => {
            path.truncate(filled);
            Ok(path)
        }
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(test)]
mod tests {
    use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::*;

    fn own() -> i32 {
        std::process::id().cast_signed()
    }

    fn find(local: SocketAddr, remote: Option<SocketAddr>) -> OpenSocket {
        let sockets = of_process(own()).unwrap();
        assert_eq!(sockets.unknown, 0);
        let found = sockets
            .open
            .into_iter()
            .find(|socket| socket.local == local && socket.remote == remote);
        found.unwrap()
    }

    #[test]
    fn a_connection_has_two_sides_and_a_listener_one() {
        for ip in ["127.0.0.1", "::1"] {
            let listener = TcpListener::bind((ip, 0)).unwrap();
            let there = listener.local_addr().unwrap();
            let client = TcpStream::connect(there).unwrap();
            let here = client.local_addr().unwrap();

            let listening = find(there, None);
            assert_eq!((listening.transport, listening.state), (Transport::Tcp, 1));
            // nobody accepted the client
            assert_eq!((listening.waiting, listening.backlog), (1, 128));
            let v6_only = there.is_ipv6().then_some(true);
            assert_eq!(listening.v6_only, v6_only, "std binds {ip} for one family");
            let connected = find(here, Some(there));
            assert_eq!(connected.state, 4);
            assert_ne!(connected.id, listening.id);
        }
    }

    #[test]
    fn a_listener_of_both_families_and_its_caller_of_ipv4() {
        let listener = TcpListener::bind("[::]:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (_accepted, _) = listener.accept().unwrap();

        let listening = find(listener.local_addr().unwrap(), None);
        assert_eq!(listening.v6_only, Some(false));
        let here = client.local_addr().unwrap();
        let mapped = |address: SocketAddr| match address {
            SocketAddr::V4(v4) => SocketAddr::new(v4.ip().to_ipv6_mapped().into(), v4.port()),
            v6 => v6,
        };
        let there = client.peer_addr().unwrap();
        find(mapped(there), Some(mapped(here)));
    }

    #[test]
    fn udp_and_its_bytes_and_a_copy_of_a_descriptor() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let place = receiver.local_addr().unwrap();
        let copy = receiver.try_clone().unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(b"12345", place).unwrap();
        copy.peek(&mut [0; 8]).unwrap();

        let all = of_process(own()).unwrap().open;
        let of_place: Vec<_> = all.iter().filter(|socket| socket.local == place).collect();
        assert_eq!(of_place.len(), 2);
        assert_eq!(of_place[0].id, of_place[1].id);
        assert_eq!(of_place[0].transport, Transport::Udp);
        assert!(of_place[0].received >= 5);
    }

    #[test]
    fn this_process_is_told_of() {
        assert!(pids().unwrap().contains(&own()));
        let found = process(own()).unwrap();
        assert_eq!(
            found.parent,
            nix::unistd::getppid().as_raw().cast_unsigned()
        );
        assert_eq!(found.uid, nix::unistd::geteuid().as_raw());
        assert!(!found.name.is_empty() && found.started > 0);
        let program = std::env::args().next().unwrap();
        assert!(
            arguments(own(), 4096)
                .unwrap()
                .starts_with(program.as_bytes())
        );
        assert!(!super::program(own()).unwrap().is_empty());
        assert!(arguments(i32::MAX, 4096).is_err());
        assert!(process(i32::MAX).is_err());
    }

    /// The child of the next test: this program once more, which waits to be ended.
    #[test]
    fn a_child_that_waits() {
        if std::env::var_os("ND_SYS_WAIT").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    #[test]
    fn an_empty_first_argument_shows_no_environment() {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg0("")
            .args(["--exact", "macos::sockets::tests::a_child_that_waits", ""])
            .env("ND_SYS_WAIT", "1")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let found = arguments(child.id().cast_signed(), 4096);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(
            found.unwrap(),
            b"\0--exact\0macos::sockets::tests::a_child_that_waits\0\0"
        );
    }
}
