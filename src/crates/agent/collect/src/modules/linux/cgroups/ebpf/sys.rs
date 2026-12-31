// SPDX-License-Identifier: GPL-3.0-or-later
//! The semaphores that the eBPF plugin and the collector share.

pub(super) use nd_sys::NamedSemaphore as Semaphore;
