// SPDX-License-Identifier: GPL-3.0-or-later
//! System V semaphores, shared memory and message queues.

use super::freebsd_module;
use crate::{Env, Failure, Module, ModuleDef, Start};

pub(super) const SEMAPHORES: ModuleDef =
    freebsd_module("kern.ipc.sem", "semaphores", Start::Module(start));
pub(super) const SHARED_MEMORY: ModuleDef =
    freebsd_module("kern.ipc.shm", "shared_memory", Start::Module(start));
pub(super) const MESSAGE_QUEUES: ModuleDef =
    freebsd_module("kern.ipc.msq", "message_queues", Start::Module(start));

fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
    Err(Failure::disable("not written yet"))
}
