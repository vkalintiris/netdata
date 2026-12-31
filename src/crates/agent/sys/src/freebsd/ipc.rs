// SPDX-License-Identifier: GPL-3.0-or-later
//! System V shared memory and message queues: the tables of the kernel, `struct shmid_kernel` and `msqid_kernel`.
//! Releases 14 and 15 have the same layout.

use std::io;

use super::sysctl;

/// The bit of the mode that says that a segment is in use, `SHMSEG_ALLOCATED`.
const SHMSEG_ALLOCATED: libc::mode_t = 0x0800;

#[repr(C)]
struct Segment {
    perm: libc::ipc_perm,
    size: usize,
    _processes: [libc::pid_t; 2],
    _attached: libc::c_int,
    _times: [libc::time_t; 3],
    _kernel_only: [*const libc::c_void; 3],
}

#[repr(C)]
struct Queue {
    _perm: libc::ipc_perm,
    _messages_list: [*const libc::c_void; 2],
    used_bytes: libc::c_ulong,
    messages: libc::c_ulong,
    /// Zero in an entry that is not in use.
    most_bytes: libc::c_ulong,
    _processes: [libc::pid_t; 2],
    _times: [libc::time_t; 3],
    _kernel_only: [*const libc::c_void; 2],
}

sysctl::kernel_structures!(Segment, Queue);

const _: () = assert!(size_of::<Segment>() == 104 && size_of::<Queue>() == 120);

/// All segments together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharedMemory {
    pub segments: u64,
    pub bytes: u64,
}

/// All queues together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MessageQueues {
    pub queues: u64,
    pub messages: u64,
    pub used_bytes: u64,
    /// The sum of the most that each queue may hold.
    pub most_bytes: u64,
}

fn segments_in(table: &[u8]) -> SharedMemory {
    let segments = sysctl::structures_in::<Segment>(table);
    let used = segments.filter(|segment| segment.perm.mode & SHMSEG_ALLOCATED != 0);
    used.fold(SharedMemory::default(), |all, segment| SharedMemory {
        segments: all.segments + 1,
        bytes: all.bytes.saturating_add(segment.size as u64),
    })
}

fn queues_in(table: &[u8]) -> MessageQueues {
    let queues = sysctl::structures_in::<Queue>(table);
    let used = queues.filter(|queue| queue.most_bytes != 0);
    used.fold(MessageQueues::default(), |all, queue| MessageQueues {
        queues: all.queues + 1,
        messages: all.messages.saturating_add(queue.messages),
        used_bytes: all.used_bytes.saturating_add(queue.used_bytes),
        most_bytes: all.most_bytes.saturating_add(queue.most_bytes),
    })
}

/// `kern.ipc.shmsegs`.
pub fn shared_memory() -> io::Result<SharedMemory> {
    Ok(segments_in(&sysctl::table_of::<Segment>(
        c"kern.ipc.shmsegs",
    )?))
}

/// `kern.ipc.msqids`.
pub fn message_queues() -> io::Result<MessageQueues> {
    Ok(queues_in(&sysctl::table_of::<Queue>(c"kern.ipc.msqids")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(size: usize, fields: &[(usize, &[u8])]) -> Vec<u8> {
        let mut entry = vec![0; size];
        for (at, value) in fields {
            entry[*at..*at + value.len()].copy_from_slice(value);
        }
        entry
    }

    /// The places are those of `offsetof()` in the headers.
    #[test]
    fn entries_in_use_are_summed() {
        let segment = |mode: u16, size: u64| {
            entry(104, &[(16, &mode.to_ne_bytes()), (32, &size.to_ne_bytes())])
        };
        let table = [segment(0x0800, 4096), segment(0, 9), segment(0x0c00, 100)].concat();
        assert_eq!(
            segments_in(&table),
            SharedMemory {
                segments: 2,
                bytes: 4196
            }
        );

        let queue = |used: u64, messages: u64, most: u64| {
            entry(
                120,
                &[
                    (48, &used.to_ne_bytes()),
                    (56, &messages.to_ne_bytes()),
                    (64, &most.to_ne_bytes()),
                ],
            )
        };
        let table = [queue(10, 2, 2048), queue(7, 7, 0), queue(1, 1, 1024)].concat();
        let sums = MessageQueues {
            queues: 2,
            messages: 3,
            used_bytes: 11,
            most_bytes: 3072,
        };
        assert_eq!(queues_in(&table), sums);
    }

    #[test]
    fn the_tables_of_this_kernel_are_whole() {
        let len = |name| sysctl::bytes(name).map(|table| table.len()).unwrap_or(1);
        assert_eq!(len(c"kern.ipc.shmsegs") % size_of::<Segment>(), 0);
        assert_eq!(len(c"kern.ipc.msqids") % size_of::<Queue>(), 0);
        assert!(shared_memory().is_ok() && message_queues().is_ok());
    }
}
