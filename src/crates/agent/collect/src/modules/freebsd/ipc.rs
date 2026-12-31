// SPDX-License-Identifier: GPL-3.0-or-later
//! System V semaphores, shared memory and message queues.

use nd_sys::freebsd::ipc::{self, MessageQueues, SharedMemory};

use super::{freebsd_module, sampled};
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start,
    common::{SEMAPHORE_ARRAYS, SEMAPHORES as SEMAPHORES_USED},
    dim, sys,
};

pub(super) const SEMAPHORES: ModuleDef = freebsd_module(
    "kern.ipc.sem",
    "semaphores",
    Start::Module(start_semaphores),
);
pub(super) const SHARED_MEMORY: ModuleDef = freebsd_module(
    "kern.ipc.shm",
    "shared_memory",
    Start::Module(start_shared_memory),
);
pub(super) const MESSAGE_QUEUES: ModuleDef = freebsd_module(
    "kern.ipc.msq",
    "message_queues",
    Start::Module(start_message_queues),
);

static MEMORY_CHARTS: [ChartDef<SharedMemory>; 2] = [
    ChartDef {
        type_id: "system",
        id: "ipc_shared_mem_segs",
        family: "ipc shared memory",
        title: "IPC Shared Memory Segments",
        units: "segments",
        priority: 1205,
        dims: &[dim("segments").absolute(|s: &SharedMemory| s.segments.into())],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "system",
        id: "ipc_shared_mem_size",
        family: "ipc shared memory",
        title: "IPC Shared Memory Segments Size",
        units: "KiB",
        priority: 1206,
        dims: &[dim("allocated")
            .scale(1, 1024)
            .absolute(|s: &SharedMemory| s.bytes.into())],
        ..ChartDef::AREA
    },
];

static QUEUE_CHARTS: [ChartDef<MessageQueues>; 3] = [
    ChartDef {
        type_id: "system",
        id: "ipc_msq_queues",
        family: "ipc message queues",
        title: "Number of IPC Message Queues",
        units: "queues",
        priority: 1200,
        dims: &[dim("queues").absolute(|q: &MessageQueues| q.queues.into())],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "system",
        id: "ipc_msq_messages",
        family: "ipc message queues",
        title: "Number of Messages in IPC Message Queues",
        units: "messages",
        priority: 1201,
        dims: &[dim("messages").absolute(|q: &MessageQueues| q.messages.into())],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "system",
        id: "ipc_msq_size",
        family: "ipc message queues",
        title: "Size of IPC Message Queues",
        units: "bytes",
        priority: 1202,
        dims: &[
            dim("allocated").absolute(|q: &MessageQueues| q.most_bytes.into()),
            dim("used").absolute(|q: &MessageQueues| q.used_bytes.into()),
        ],
        ..ChartDef::LINE
    },
];

struct Semaphores {
    used: Charts<u64>,
    arrays: Charts<u64>,
}

impl Module for Semaphores {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let (arrays, semaphores) = sys::semaphores_used()?;
        self.used.update(cx, &semaphores);
        self.arrays.update(cx, &arrays);
        Ok(())
    }
}

fn start_semaphores(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let used = env.table(&SEMAPHORES_USED);
    let arrays = env.table(&SEMAPHORE_ARRAYS);
    if used.is_all_off() {
        return Err(Failure::disable("all its charts are switched off"));
    }
    if let Err(error) = sys::semaphores_used() {
        return Err(Failure::disable(error.to_string()));
    }
    Ok(Box::new(Semaphores {
        used: used.charts(Instance::default()),
        arrays: arrays.charts(Instance::default()),
    }))
}

fn start_shared_memory(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &MEMORY_CHARTS, ipc::shared_memory)
}

fn start_message_queues(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &QUEUE_CHARTS, ipc::message_queues)
}
