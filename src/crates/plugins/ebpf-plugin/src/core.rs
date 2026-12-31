// SPDX-License-Identifier: GPL-3.0-or-later
//! The CO-RE files. Each holds its counters in up to three variants, for different ways of attaching; here is which programs form a variant,
//! and where they go. The sections of these files often name no real function.

use crate::points::{Hook, Hook::*, Point};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// `fentry` and `fexit`: the cheapest, needs a kernel that can do it.
    Trampoline,
    Probe,
    Tracepoint,
}

/// Points of a file whose sections tell the places, because it has only tracepoints: `softirq`, `hardirq`, `oomkill`.
pub const TRACEPOINTS_ONLY: [&str; 3] = ["softirq", "hardirq", "oomkill"];

pub fn mount(way: Way) -> Vec<Point<'static>> {
    let (mount, umount) = (Syscall("mount"), Syscall("umount"));
    match way {
        Way::Trampoline => vec![
            Point::required("netdata_mount_fentry", mount),
            Point::required("netdata_mount_fexit", mount),
            Point::required("netdata_umount_fentry", umount),
            Point::required("netdata_umount_fexit", umount),
        ],
        Way::Probe => vec![
            Point::required("netdata_mount_probe", mount),
            Point::required("netdata_mount_retprobe", mount),
            Point::required("netdata_umount_probe", umount),
            Point::required("netdata_umount_retprobe", umount),
        ],
        Way::Tracepoint => vec![
            Point::required("netdata_mount_exit", syscall_tracepoint("sys_exit_mount")),
            Point::required("netdata_umount_exit", syscall_tracepoint("sys_exit_umount")),
        ],
    }
}

/// The file `sync` serves one system call each time it is loaded.
pub fn sync(call: &'static str, way: Way) -> Vec<Point<'static>> {
    vec![match way {
        // where `sync` has another name in the types of the kernel, only the probe finds it
        Way::Trampoline => Point::required("netdata_sync_fentry", Syscall(call))
            .or("netdata_sync_kprobe", Syscall(call)),
        Way::Probe => Point::required("netdata_sync_kprobe", Syscall(call)),
        Way::Tracepoint => match call {
            "syncfs" => Point::required(
                "netdata_syncfs_entry",
                syscall_tracepoint("sys_enter_syncfs"),
            ),
            "msync" => {
                Point::required("netdata_msync_entry", syscall_tracepoint("sys_enter_msync"))
            }
            "fsync" => {
                Point::required("netdata_fsync_entry", syscall_tracepoint("sys_enter_fsync"))
            }
            "fdatasync" => Point::required(
                "netdata_fdatasync_entry",
                syscall_tracepoint("sys_enter_fdatasync"),
            ),
            "sync_file_range" => Point::required(
                "netdata_sync_file_range_entry",
                syscall_tracepoint("sys_enter_sync_file_range"),
            ),
            _ => Point::required("netdata_sync_entry", syscall_tracepoint("sys_enter_sync")),
        },
    }]
}

pub fn swap(way: Way) -> Vec<Point<'static>> {
    let functions = |read_folio, readpage, writepage, write_inner| {
        vec![
            Point::required(read_folio, Function("swap_read_folio"))
                .or(readpage, Function("swap_readpage")),
            // the first calls the second, so only one may be taken
            Point::required(writepage, Function("swap_writepage"))
                .or(write_inner, Function("__swap_writepage")),
        ]
    };
    match way {
        Way::Trampoline => functions(
            "netdata_swap_read_folio_fentry",
            "netdata_swap_readpage_fentry",
            "netdata_swap_writepage_fentry",
            "netdata___swap_writepage_fentry",
        ),
        Way::Probe | Way::Tracepoint => functions(
            "netdata_swap_read_folio_probe",
            "netdata_swap_readpage_probe",
            "netdata_swap_writepage_probe",
            "netdata___swap_writepage_probe",
        ),
    }
}

/// Where `md` is a module, this file cannot be used and the legacy one must be: `aya` knows only the types of the kernel itself, not those of
/// its modules.
pub fn mdflush(way: Way) -> Vec<Point<'static>> {
    let program = match way {
        Way::Trampoline => "netdata_md_flush_request_fentry",
        Way::Probe | Way::Tracepoint => "netdata_md_flush_request_kprobe",
    };
    vec![Point::required(program, Function("md_flush_request"))]
}

pub fn disk() -> Vec<Point<'static>> {
    let mut points = vec![
        Point::required("netdata_block_rq_issue", Function("blk_mq_start_request")),
        Point::required("netdata_block_rq_complete", Function("blk_mq_end_request")),
        Point::optional(
            "netdata_blk_complete_request",
            Function("blk_complete_request"),
        ),
    ];
    points.extend(disk_extras());
    points
}

/// For CO-RE and legacy files alike. SCSI, and with it SATA, completes requests without `blk_mq_end_request`; kernels before 5.0 have disks
/// with a single queue. A request that is seen twice is counted once, since the first removes it from the table of those under way.
pub fn disk_extras() -> [Point<'static>; 2] {
    [
        Point::optional(
            "netdata_block_rq_complete",
            Function("__blk_mq_end_request"),
        )
        .or("netdata_block_rq_complete", Function("blk_mq_free_request")),
        Point::optional("netdata_block_rq_issue", Function("blk_start_request")),
    ]
}

/// The functions of a file system that are timed: reading, writing, opening, a second one for opening, and syncing (for NFS: attributes).
pub struct Filesystem {
    pub name: &'static str,
    pub read: &'static str,
    pub write: &'static str,
    pub open: &'static str,
    pub second_open: Option<&'static str>,
    pub sync: &'static str,
}

pub const FILESYSTEMS: [Filesystem; 5] = [
    Filesystem {
        name: "ext4",
        read: "ext4_file_read_iter",
        write: "ext4_file_write_iter",
        open: "ext4_file_open",
        second_open: None,
        sync: "ext4_sync_file",
    },
    Filesystem {
        name: "xfs",
        read: "xfs_file_read_iter",
        write: "xfs_file_write_iter",
        open: "xfs_file_open",
        second_open: None,
        sync: "xfs_file_fsync",
    },
    // `nfs_open` would miss version 4, which has a function of its own
    Filesystem {
        name: "nfs",
        read: "nfs_file_read",
        write: "nfs_file_write",
        open: "nfs_file_open",
        second_open: Some("nfs4_file_open"),
        sync: "nfs_getattr",
    },
    Filesystem {
        name: "zfs",
        read: "zpl_iter_read",
        write: "zpl_iter_write",
        open: "zpl_open",
        second_open: None,
        sync: "zpl_fsync",
    },
    Filesystem {
        name: "btrfs",
        read: "btrfs_file_read_iter",
        write: "btrfs_file_write_iter",
        open: "btrfs_file_open",
        second_open: None,
        sync: "btrfs_sync_file",
    },
];

/// Always probes: file systems are modules, and not every distribution describes the types of modules.
pub fn filesystem(fs: &Filesystem) -> Vec<Point<'static>> {
    let mut points = vec![
        Point::required("netdata_fs_file_read_probe", Function(fs.read)),
        Point::required("netdata_fs_file_write_probe", Function(fs.write)),
        Point::required("netdata_fs_file_open_probe", Function(fs.open)),
        Point::required("netdata_fs_getattr_probe", Function(fs.sync)),
        Point::required("netdata_fs_file_read_retprobe", Function(fs.read)),
        Point::required("netdata_fs_file_write_retprobe", Function(fs.write)),
        Point::required("netdata_fs_file_open_retprobe", Function(fs.open)),
        Point::required("netdata_fs_getattr_retprobe", Function(fs.sync)),
    ];
    if let Some(second) = fs.second_open {
        points.push(Point::optional(
            "netdata_fs_2nd_file_open_probe",
            Function(second),
        ));
        points.push(Point::optional(
            "netdata_fs_2nd_file_open_retprobe",
            Function(second),
        ));
    }
    points
}

pub fn shm(way: Way) -> Vec<Point<'static>> {
    let calls = ["shmget", "shmat", "shmdt", "shmctl"];
    match way {
        Way::Trampoline => [
            "netdata_shmget_fentry",
            "netdata_shmat_fentry",
            "netdata_shmdt_fentry",
            "netdata_shmctl_fentry",
        ]
        .into_iter()
        .zip(calls)
        .map(|(program, call)| Point::required(program, Syscall(call)))
        .collect(),
        Way::Probe => [
            "netdata_shmget_probe",
            "netdata_shmat_probe",
            "netdata_shmdt_probe",
            "netdata_shmctl_probe",
        ]
        .into_iter()
        .zip(calls)
        .map(|(program, call)| Point::required(program, Syscall(call)))
        .collect(),
        Way::Tracepoint => vec![
            Point::required(
                "netdata_syscall_shmget",
                syscall_tracepoint("sys_enter_shmget"),
            ),
            Point::required(
                "netdata_syscall_shmat",
                syscall_tracepoint("sys_enter_shmat"),
            ),
            Point::required(
                "netdata_syscall_shmdt",
                syscall_tracepoint("sys_enter_shmdt"),
            ),
            Point::required(
                "netdata_syscall_shmctl",
                syscall_tracepoint("sys_enter_shmctl"),
            ),
        ],
    }
}

/// With trampolines, errors come at no extra cost, so they are always counted; with probes only if `errors` asks for it.
pub fn vfs(way: Way, errors: bool) -> Vec<Point<'static>> {
    let at = |list: [(&'static str, &'static str); 8]| {
        list.into_iter()
            .map(|(program, function)| Point::required(program, Function(function)))
            .collect()
    };
    match (way, errors) {
        (Way::Trampoline, _) => at([
            ("netdata_vfs_write_fexit", "vfs_write"),
            ("netdata_vfs_writev_fexit", "vfs_writev"),
            ("netdata_vfs_read_fexit", "vfs_read"),
            ("netdata_vfs_readv_fexit", "vfs_readv"),
            ("netdata_vfs_unlink_fentry", "vfs_unlink"),
            ("netdata_vfs_fsync_fexit", "vfs_fsync"),
            ("netdata_vfs_open_fexit", "vfs_open"),
            ("netdata_vfs_create_fentry", "vfs_create"),
        ]),
        (_, false) => at([
            ("netdata_vfs_write_kprobe", "vfs_write"),
            ("netdata_vfs_writev_kprobe", "vfs_writev"),
            ("netdata_vfs_read_kprobe", "vfs_read"),
            ("netdata_vfs_readv_kprobe", "vfs_readv"),
            ("netdata_vfs_unlink_kprobe", "vfs_unlink"),
            ("netdata_vfs_fsync_kprobe", "vfs_fsync"),
            ("netdata_vfs_open_kprobe", "vfs_open"),
            ("netdata_vfs_create_kprobe", "vfs_create"),
        ]),
        (_, true) => at([
            ("netdata_vfs_write_kretprobe", "vfs_write"),
            ("netdata_vfs_writev_kretprobe", "vfs_writev"),
            ("netdata_vfs_read_kretprobe", "vfs_read"),
            ("netdata_vfs_readv_kretprobe", "vfs_readv"),
            ("netdata_vfs_unlink_kretprobe", "vfs_unlink"),
            ("netdata_vfs_fsync_kretprobe", "vfs_fsync"),
            ("netdata_vfs_open_kretprobe", "vfs_open"),
            ("netdata_vfs_create_kretprobe", "vfs_create"),
        ]),
    }
}

pub fn process(way: Way) -> Vec<Point<'static>> {
    let sched = |name| Tracepoint {
        category: "sched",
        name,
    };
    let mut points = vec![
        Point::required(
            "netdata_tracepoint_sched_process_exit",
            sched("sched_process_exit"),
        ),
        Point::required(
            "netdata_tracepoint_sched_process_exec",
            sched("sched_process_exec"),
        ),
        Point::required("netdata_wake_up_new_task", Function("wake_up_new_task")),
    ];
    points.extend(match way {
        Way::Trampoline => vec![
            // trampolines cannot be put on a part
            Point::required("netdata_release_task_probe", Part("release_task"))
                .or("netdata_release_task_fentry", Function("release_task")),
            Point::required("netdata_clone_fexit", Syscall("clone")),
            Point::optional("netdata_clone3_fexit", Syscall("clone3")),
        ],
        Way::Probe => vec![
            Point::required("netdata_release_task_probe", Part("release_task"))
                .or("netdata_release_task_probe", Function("release_task")),
            Point::required("netdata_kernel_clone_probe", Function("kernel_clone"))
                .or("netdata_do_fork_probe", Function("_do_fork")),
        ],
        Way::Tracepoint => vec![
            Point::required("netdata_release_task_probe", Part("release_task"))
                .or("netdata_release_task_probe", Function("release_task")),
            Point::required("netdata_clone_exit", syscall_tracepoint("sys_exit_clone")),
            Point::optional("netdata_clone3_exit", syscall_tracepoint("sys_exit_clone3")),
            Point::required("netdata_fork_exit", syscall_tracepoint("sys_exit_fork")),
            Point::required("netdata_vfork_exit", syscall_tracepoint("sys_exit_vfork")),
        ],
    });
    points
}

fn syscall_tracepoint(name: &'static str) -> Hook<'static> {
    Tracepoint {
        category: "syscalls",
        name,
    }
}
