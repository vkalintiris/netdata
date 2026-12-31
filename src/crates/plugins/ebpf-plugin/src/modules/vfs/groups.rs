// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of each cgroup and of each systemd service: the calls, bytes and errors of its processes. They differ from each other in the
//! names of the dimensions, the contexts and the priorities.

use nd_plugin::{ChartDef, ChartType, dim};

use super::{
    row::{BYTES, CREATE, ERRORS as FAILED, FSYNC, OPEN, READ, READV, UNLINK, WRITE, WRITEV},
    sum,
};

const SERVICE: ChartDef<[u64; 20]> = ChartDef {
    type_id: "{}",
    family: "vfs",
    units: "calls/s",
    ..ChartDef::STACKED
};

const CGROUP: ChartDef<[u64; 20]> = ChartDef {
    kind: ChartType::Line,
    ..SERVICE
};

pub const CGROUP_CALLS: &[ChartDef<[u64; 20]>] = &[
    ChartDef {
        id: "file_deleted",
        context: "cgroup.vfs_unlink",
        title: "Files deleted",
        priority: 45500,
        dims: &[dim("vfs_unlink")
            .named("delete")
            .incremental(|s| s[UNLINK].into())],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_write_call",
        context: "cgroup.vfs_write",
        title: "Write to disk",
        priority: 45501,
        dims: &[dim("vfs_write")
            .named("write")
            .incremental(|s| sum(s[WRITE], s[WRITEV]))],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_read_call",
        context: "cgroup.vfs_read",
        title: "Read from disk",
        priority: 45503,
        dims: &[dim("vfs_read")
            .named("read")
            .incremental(|s| sum(s[READ], s[READV]))],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_write_bytes",
        context: "cgroup.vfs_write_bytes",
        title: "Bytes written on disk",
        priority: 45505,
        units: "bytes/s",
        dims: &[dim("vfs_write")
            .named("write")
            .incremental(|s| sum(s[WRITE + BYTES], s[WRITEV + BYTES]))],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_read_bytes",
        context: "cgroup.vfs_read_bytes",
        title: "Bytes read from disk",
        priority: 45506,
        units: "bytes/s",
        dims: &[dim("vfs_read")
            .named("read")
            .incremental(|s| sum(s[READ + BYTES], s[READV + BYTES]))],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_fsync",
        context: "cgroup.vfs_fsync",
        title: "Calls to vfs_fsync.",
        priority: 45507,
        dims: &[dim("vfs_fsync")
            .named("fsync")
            .incremental(|s| s[FSYNC].into())],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_open",
        context: "cgroup.vfs_open",
        title: "Calls to vfs_open.",
        priority: 45509,
        dims: &[dim("vfs_open")
            .named("open")
            .incremental(|s| s[OPEN].into())],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_create",
        context: "cgroup.vfs_create",
        title: "Calls to vfs_create.",
        priority: 45511,
        dims: &[dim("vfs_create")
            .named("create")
            .incremental(|s| s[CREATE].into())],
        ..CGROUP
    },
];

pub const CGROUP_ERRORS: &[ChartDef<[u64; 20]>] = &[
    ChartDef {
        id: "vfs_write_error",
        context: "cgroup.vfs_write_error",
        title: "Fails to write",
        priority: 45502,
        dims: &[dim("vfs_write")
            .named("write")
            .incremental(|s| sum(s[WRITE + FAILED], s[WRITEV + FAILED]))],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_read_error",
        context: "cgroup.vfs_read_error",
        title: "Fails to read",
        priority: 45504,
        dims: &[dim("vfs_read")
            .named("read")
            .incremental(|s| sum(s[READ + FAILED], s[READV + FAILED]))],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_fsync_error",
        context: "cgroup.vfs_fsync_error",
        title: "Sync error",
        priority: 45508,
        dims: &[dim("vfs_fsync")
            .named("fsync")
            .incremental(|s| s[FSYNC + FAILED].into())],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_open_error",
        context: "cgroup.vfs_open_error",
        title: "Open error",
        priority: 45510,
        dims: &[dim("vfs_open")
            .named("open")
            .incremental(|s| s[OPEN + FAILED].into())],
        ..CGROUP
    },
    ChartDef {
        id: "vfs_create_error",
        context: "cgroup.vfs_create_error",
        title: "Create error",
        priority: 45512,
        dims: &[dim("vfs_create")
            .named("create")
            .incremental(|s| s[CREATE + FAILED].into())],
        ..CGROUP
    },
];

pub const SERVICE_CALLS: &[ChartDef<[u64; 20]>] = &[
    ChartDef {
        id: "file_deleted",
        context: "systemd.service.vfs_unlink",
        title: "Files deleted",
        priority: 20065,
        dims: &[dim("calls").incremental(|s| s[UNLINK].into())],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_write_call",
        context: "systemd.service.vfs_write",
        title: "Write to disk",
        priority: 20066,
        dims: &[dim("calls").incremental(|s| sum(s[WRITE], s[WRITEV]))],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_read_call",
        context: "systemd.service.vfs_read",
        title: "Read from disk",
        priority: 20068,
        dims: &[dim("calls").incremental(|s| sum(s[READ], s[READV]))],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_write_bytes",
        context: "systemd.service.vfs_write_bytes",
        title: "Bytes written on disk",
        priority: 20070,
        units: "bytes/s",
        dims: &[dim("bytes").incremental(|s| sum(s[WRITE + BYTES], s[WRITEV + BYTES]))],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_read_bytes",
        context: "systemd.service.vfs_read_bytes",
        title: "Bytes read from disk",
        priority: 20071,
        units: "bytes/s",
        dims: &[dim("bytes").incremental(|s| sum(s[READ + BYTES], s[READV + BYTES]))],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_fsync",
        context: "systemd.service.vfs_fsync",
        title: "Calls to vfs_fsync.",
        priority: 20072,
        dims: &[dim("calls").incremental(|s| s[FSYNC].into())],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_open",
        context: "systemd.service.vfs_open",
        title: "Calls to vfs_open.",
        priority: 20074,
        dims: &[dim("calls").incremental(|s| s[OPEN].into())],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_create",
        context: "systemd.service.vfs_create",
        title: "Calls to vfs_create.",
        priority: 20076,
        dims: &[dim("calls").incremental(|s| s[CREATE].into())],
        ..SERVICE
    },
];

pub const SERVICE_ERRORS: &[ChartDef<[u64; 20]>] = &[
    ChartDef {
        id: "vfs_write_error",
        context: "systemd.service.vfs_write_error",
        title: "Fails to write",
        priority: 20067,
        dims: &[dim("calls").incremental(|s| sum(s[WRITE + FAILED], s[WRITEV + FAILED]))],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_read_error",
        context: "systemd.service.vfs_read_error",
        title: "Fails to read",
        priority: 20069,
        dims: &[dim("calls").incremental(|s| sum(s[READ + FAILED], s[READV + FAILED]))],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_fsync_error",
        context: "systemd.service.vfs_fsync_error",
        title: "Sync error",
        priority: 20073,
        dims: &[dim("calls").incremental(|s| s[FSYNC + FAILED].into())],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_open_error",
        context: "systemd.service.vfs_open_error",
        title: "Open error",
        priority: 20075,
        dims: &[dim("calls").incremental(|s| s[OPEN + FAILED].into())],
        ..SERVICE
    },
    ChartDef {
        id: "vfs_create_error",
        context: "systemd.service.vfs_create_error",
        title: "Create error",
        priority: 20077,
        dims: &[dim("calls").incremental(|s| s[CREATE + FAILED].into())],
        ..SERVICE
    },
];
