// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of each application: the calls, bytes and errors of its processes. Two functions that write, and two that read, are added up.

use nd_plugin::{ChartDef, dim};

use super::{
    row::{BYTES, CREATE, ERRORS as FAILED, FSYNC, OPEN, READ, READV, UNLINK, WRITE, WRITEV},
    sum,
};

const APP: ChartDef<[u64; 20]> = ChartDef {
    type_id: "app",
    family: "vfs",
    units: "calls/s",
    ..ChartDef::STACKED
};

pub const CALLS: &[ChartDef<[u64; 20]>] = &[
    ChartDef {
        id: "{}_ebpf_call_vfs_unlink",
        context: "app.ebpf_call_vfs_unlink",
        title: "Files deleted.",
        priority: 20275,
        dims: &[dim("calls").incremental(|s| s[UNLINK].into())],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_write",
        context: "app.ebpf_call_vfs_write",
        title: "Write to disk.",
        priority: 20276,
        dims: &[dim("calls").incremental(|s| sum(s[WRITE], s[WRITEV]))],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_read",
        context: "app.ebpf_call_vfs_read",
        title: "Read from disk.",
        priority: 20278,
        dims: &[dim("calls").incremental(|s| sum(s[READ], s[READV]))],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_write_bytes",
        context: "app.ebpf_call_vfs_write_bytes",
        title: "Bytes written on disk.",
        priority: 20280,
        units: "bytes/s",
        dims: &[dim("writes").incremental(|s| sum(s[WRITE + BYTES], s[WRITEV + BYTES]))],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_read_bytes",
        context: "app.ebpf_call_vfs_read_bytes",
        title: "Bytes read from disk.",
        priority: 20281,
        units: "bytes/s",
        dims: &[dim("reads").incremental(|s| sum(s[READ + BYTES], s[READV + BYTES]))],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_fsync",
        context: "app.ebpf_call_vfs_fsync",
        title: "Calls to vfs_fsync.",
        priority: 20282,
        dims: &[dim("calls").incremental(|s| s[FSYNC].into())],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_open",
        context: "app.ebpf_call_vfs_open",
        title: "Calls to vfs_open.",
        priority: 20284,
        dims: &[dim("calls").incremental(|s| s[OPEN].into())],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_create",
        context: "app.ebpf_call_vfs_create",
        title: "Calls to vfs_create.",
        priority: 20286,
        dims: &[dim("calls").incremental(|s| s[CREATE].into())],
        ..APP
    },
];

pub const ERRORS: &[ChartDef<[u64; 20]>] = &[
    ChartDef {
        id: "{}_ebpf_call_vfs_write_error",
        context: "app.ebpf_call_vfs_write_error",
        title: "Fails to write.",
        priority: 20277,
        dims: &[dim("calls").incremental(|s| sum(s[WRITE + FAILED], s[WRITEV + FAILED]))],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_read_error",
        context: "app.ebpf_call_vfs_read_error",
        title: "Fails to read.",
        priority: 20279,
        dims: &[dim("calls").incremental(|s| sum(s[READ + FAILED], s[READV + FAILED]))],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_fsync_error",
        context: "app.ebpf_call_vfs_fsync_error",
        title: "Fails to sync.",
        priority: 20283,
        dims: &[dim("calls").incremental(|s| s[FSYNC + FAILED].into())],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_open_error",
        context: "app.ebpf_call_vfs_open_error",
        title: "Fails to open.",
        priority: 20285,
        dims: &[dim("calls").incremental(|s| s[OPEN + FAILED].into())],
        ..APP
    },
    ChartDef {
        id: "{}_ebpf_call_vfs_create_error",
        context: "app.ebpf_call_vfs_create_error",
        title: "Fails to create a file.",
        priority: 20287,
        dims: &[dim("calls").incremental(|s| s[CREATE + FAILED].into())],
        ..APP
    },
];
