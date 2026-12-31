// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of the whole host: calls, bytes and errors of the functions of the virtual file system. Two functions that write, and two that
//! read, make one dimension each.

use nd_plugin::{ChartDef, Dim, dim};

use super::{
    sum,
    total::{
        BYTES as OFFSET_BYTES, CREATE, ERRORS as OFFSET_ERRORS, FSYNC, OPEN, READ, READV, UNLINK,
        WRITE, WRITEV,
    },
};
use crate::modules::counted::Host;

const HOST: ChartDef<Host<20>> = ChartDef {
    type_id: "filesystem",
    family: "vfs",
    units: "calls/s",
    ..ChartDef::LINE
};

pub const CALLS: &[ChartDef<Host<20>>] = &[
    ChartDef {
        id: "vfs_deleted_objects",
        context: "filesystem.vfs_deleted_objects",
        title: "Remove files",
        priority: 2150,
        dims: &[dim("vfs_unlink")
            .named("delete")
            .incremental(|s| s.now[UNLINK].into())],
        ..HOST
    },
    ChartDef {
        id: "vfs_io",
        context: "filesystem.vfs_io",
        title: "Calls to IO",
        priority: 2151,
        dims: IO,
        ..HOST
    },
    ChartDef {
        id: "vfs_io_bytes",
        context: "filesystem.vfs_io_bytes",
        title: "Bytes written and read",
        priority: 2152,
        units: "bytes/s",
        dims: BYTES,
        ..HOST
    },
    ChartDef {
        id: "vfs_fsync",
        context: "filesystem.vfs_fsync",
        title: "Calls to vfs_fsync.",
        priority: 2154,
        dims: &[dim("vfs_fsync")
            .named("fsync")
            .incremental(|s| s.now[FSYNC].into())],
        ..HOST
    },
    ChartDef {
        id: "vfs_open",
        context: "filesystem.vfs_open",
        title: "Calls to vfs_open.",
        priority: 2156,
        dims: &[dim("vfs_open")
            .named("open")
            .incremental(|s| s.now[OPEN].into())],
        ..HOST
    },
    ChartDef {
        id: "vfs_create",
        context: "filesystem.vfs_create",
        title: "Calls to vfs_create.",
        priority: 2158,
        dims: &[dim("vfs_create")
            .named("create")
            .incremental(|s| s.now[CREATE].into())],
        ..HOST
    },
];

pub const ERRORS: &[ChartDef<Host<20>>] = &[
    ChartDef {
        id: "vfs_io_error",
        context: "filesystem.vfs_io_error",
        title: "Fails to write or read",
        priority: 2153,
        dims: IO_ERRORS,
        ..HOST
    },
    ChartDef {
        id: "vfs_fsync_error",
        context: "filesystem.vfs_fsync_error",
        title: "Fails to synchronize",
        priority: 2155,
        dims: &[dim("vfs_fsync")
            .named("fsync")
            .incremental(|s| s.now[FSYNC + OFFSET_ERRORS].into())],
        ..HOST
    },
    ChartDef {
        id: "vfs_open_error",
        context: "filesystem.vfs_open_error",
        title: "Fails to open a file",
        priority: 2157,
        dims: &[dim("vfs_open")
            .named("open")
            .incremental(|s| s.now[OPEN + OFFSET_ERRORS].into())],
        ..HOST
    },
    ChartDef {
        id: "vfs_create_error",
        context: "filesystem.vfs_create_error",
        title: "Fails to create a file.",
        priority: 2159,
        dims: &[dim("vfs_create")
            .named("create")
            .incremental(|s| s.now[CREATE + OFFSET_ERRORS].into())],
        ..HOST
    },
];

const IO: &[Dim<Host<20>>] = &[
    dim("vfs_read")
        .named("read")
        .incremental(|s| sum(s.now[READ], s.now[READV])),
    dim("vfs_write")
        .named("write")
        .incremental(|s| sum(s.now[WRITE], s.now[WRITEV])),
];

const IO_ERRORS: &[Dim<Host<20>>] = &[
    dim("vfs_read")
        .named("read")
        .incremental(|s| sum(s.now[READ + OFFSET_ERRORS], s.now[READV + OFFSET_ERRORS])),
    dim("vfs_write")
        .named("write")
        .incremental(|s| sum(s.now[WRITE + OFFSET_ERRORS], s.now[WRITEV + OFFSET_ERRORS])),
];

/// Written is drawn below the line.
const BYTES: &[Dim<Host<20>>] = &[
    dim("vfs_read")
        .named("read")
        .incremental(|s| sum(s.now[READ + OFFSET_BYTES], s.now[READV + OFFSET_BYTES])),
    dim("vfs_write")
        .named("write")
        .scale(-1, 1)
        .incremental(|s| sum(s.now[WRITE + OFFSET_BYTES], s.now[WRITEV + OFFSET_BYTES])),
];
