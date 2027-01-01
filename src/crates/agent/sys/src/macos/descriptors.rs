// SPDX-License-Identifier: GPL-3.0-or-later
//! What a process has open, of any kind. For processes of other users it takes root.

use std::io;

use super::{ffi, proc};

/// The numbers tell one thing from another of its kind, in whichever processes it is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Also a directory, a device, or a pipe with a name.
    File {
        device: u32,
        inode: u64,
    },
    /// One end of it.
    Pipe(u64),
    Socket(u64),
    /// A queue of events, a semaphore, shared memory.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub number: u32,
    pub kind: Kind,
}

/// In the order of their numbers. What is closed meanwhile is left out.
///
/// The kernel asks the file system about each file, so this **waits when a server does not answer**.
pub fn of_process(pid: i32) -> io::Result<Vec<Descriptor>> {
    let open = proc::list::<libc::proc_fdinfo>(pid, libc::PROC_PIDLISTFDS, 0)?;
    let mut all: Vec<_> = open.iter().filter_map(|one| descriptor(pid, one)).collect();
    all.sort_unstable_by_key(|one| one.number);
    Ok(all)
}

fn descriptor(pid: i32, open: &libc::proc_fdinfo) -> Option<Descriptor> {
    let fd = open.proc_fd;
    let kind = match open.proc_fdtype.cast_signed() {
        libc::PROX_FDTYPE_VNODE => {
            let file: ffi::VnodeFdInfo = proc::file_info(pid, fd, ffi::PROC_PIDFDVNODEINFO).ok()?;
            let stat = file.vnode.vi_stat;
            Kind::File {
                device: stat.vst_dev,
                inode: stat.vst_ino,
            }
        }
        libc::PROX_FDTYPE_PIPE => {
            let pipe: ffi::PipeFdInfo = proc::file_info(pid, fd, ffi::PROC_PIDFDPIPEINFO).ok()?;
            Kind::Pipe(pipe.handle)
        }
        libc::PROX_FDTYPE_SOCKET => {
            let socket: ffi::SocketFdInfo =
                proc::file_info(pid, fd, ffi::PROC_PIDFDSOCKETINFO).ok()?;
            Kind::Socket(socket.handle)
        }
        _ => Kind::Other,
    };
    Some(Descriptor {
        number: u32::try_from(fd).ok()?,
        kind,
    })
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::net::UdpSocket;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    use super::*;

    #[test]
    fn own_descriptors_are_found() {
        let file = File::open("/etc/hosts").unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (end, other) = std::io::pipe().unwrap();
        // SAFETY: always safe to call; what it returns is ours alone
        let queue = unsafe { libc::kqueue() };
        let again = socket.try_clone().unwrap();

        let all = of_process(proc::this()).unwrap();
        // SAFETY: nothing else owns it
        unsafe { libc::close(queue) };
        assert!(all.is_sorted_by_key(|one| one.number));
        let find = |fd: i32| {
            let found = all.iter().find(|one| one.number == fd.cast_unsigned());
            found.unwrap().kind
        };
        let meta = file.metadata().unwrap();
        let expected = Kind::File {
            device: meta.dev() as u32,
            inode: meta.ino(),
        };
        assert_eq!(find(file.as_raw_fd()), expected);
        let (end, other) = (find(end.as_raw_fd()), find(other.as_raw_fd()));
        assert!(matches!((end, other), (Kind::Pipe(1..), Kind::Pipe(1..))) && end != other);
        let found = find(socket.as_raw_fd());
        assert!(matches!(found, Kind::Socket(1..)));
        assert_eq!(found, find(again.as_raw_fd()));
        assert_eq!(find(queue), Kind::Other);
        assert!(of_process(-1).is_err());
    }
}
