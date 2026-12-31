// SPDX-License-Identifier: GPL-3.0-or-later
//! What a process has open (`struct kinfo_file`), of any kind. `sockets` has more about those of TCP and UDP.

use std::io;
use std::mem::offset_of;

use libc::{kinfo_file, rlimit};

use super::sysctl;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Also a directory, a device, or a pipe with a name.
    File,
    Pipe,
    Socket,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Descriptor<'a> {
    pub number: u32,
    pub kind: Kind,
    /// Tells one pipe or socket from another, by its address, and one file from another in a file system, by its inode.
    /// Without a meaning for the other kinds.
    pub object: u64,
    /// Of a file; empty when the kernel does not know it. Other kinds can have a text of another meaning here.
    pub path: &'a [u8],
}

/// The records of a process for [`in_records`]. For one of another user it takes root.
///
/// The kernel asks the file system about each file, so this waits when a server does not answer.
pub fn of_process(pid: i32) -> io::Result<Vec<u8>> {
    sysctl::bytes_of(&[
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_FILEDESC,
        pid,
    ])
}

/// In the order of their numbers.
pub fn in_records(mut records: &[u8]) -> impl Iterator<Item = Descriptor<'_>> {
    std::iter::from_fn(move || {
        // each begins with its size, as the path is cut to its length
        let size = usize::try_from(number(records, 0)?)
            .ok()
            .filter(|size| *size > 0)?;
        let (record, rest) = records.split_at_checked(size)?;
        records = rest;
        Some(descriptor(record))
    })
    .flatten()
}

/// `None` for what has no number: the directory, the program and the terminal of the process.
fn descriptor(record: &[u8]) -> Option<Descriptor<'_>> {
    // in `kf_un`, which `libc` does not describe: `kf_sock_pcb`, `kf_pipe_addr` and `kf_file_fileid` are at the same place
    const OBJECT: usize = 304;
    let object = record.get(OBJECT..)?.first_chunk().copied()?;
    let path = record.get(offset_of!(kinfo_file, kf_path)..)?;
    Some(Descriptor {
        number: u32::try_from(number(record, offset_of!(kinfo_file, kf_fd))?).ok()?,
        kind: match number(record, offset_of!(kinfo_file, kf_type))? {
            libc::KF_TYPE_VNODE | libc::KF_TYPE_FIFO => Kind::File,
            libc::KF_TYPE_PIPE => Kind::Pipe,
            libc::KF_TYPE_SOCKET => Kind::Socket,
            _ => Kind::Other,
        },
        object: u64::from_ne_bytes(object),
        path: path.split(|byte| *byte == 0).next()?,
    })
}

fn number(record: &[u8], at: usize) -> Option<i32> {
    let bytes = record.get(at..)?.first_chunk().copied()?;
    Some(i32::from_ne_bytes(bytes))
}

/// How many descriptors a process may have; `None` without a limit.
pub fn limit(pid: i32) -> io::Result<Option<u64>> {
    let value = sysctl::bytes_of(&[
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_RLIMIT,
        pid,
        libc::RLIMIT_NOFILE,
    ])?;
    let limits = sysctl::structures_in::<rlimit>(&value).next();
    let limits = limits.ok_or(io::ErrorKind::InvalidData)?;
    Ok(u64::try_from(limits.rlim_cur)
        .ok()
        .filter(|_| limits.rlim_cur != libc::RLIM_INFINITY))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::net::UdpSocket;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn own_descriptors_are_found() {
        let own = nix::unistd::getpid().as_raw();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("file");
        let file = File::create(&path).unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (end, other) = std::io::pipe().unwrap();

        let records = of_process(own).unwrap();
        let all: Vec<_> = in_records(&records).collect();
        let find = |fd: i32| {
            let found = all.iter().find(|one| one.number == fd.cast_unsigned());
            *found.unwrap()
        };
        assert!(all.is_sorted_by_key(|one| one.number));
        let found = find(file.as_raw_fd());
        assert_eq!(found.kind, Kind::File);
        assert_eq!(found.path, path.as_os_str().as_encoded_bytes());
        assert_eq!(found.object, file.metadata().unwrap().ino());
        let found = find(socket.as_raw_fd());
        assert_eq!(found.kind, Kind::Socket);
        let (end, other) = (find(end.as_raw_fd()), find(other.as_raw_fd()));
        assert_eq!((end.kind, other.kind), (Kind::Pipe, Kind::Pipe));
        assert!(end.object != other.object && end.object != 0);

        let (soft, _) =
            nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE).unwrap();
        assert_eq!(limit(own).unwrap(), Some(soft.cast_unsigned()));
    }

    #[test]
    fn records_that_are_cut_end_there() {
        for size in [0, 3, 8, 400] {
            assert_eq!(in_records(&vec![1; size]).count(), 0);
        }
    }
}
