// SPDX-License-Identifier: GPL-3.0-or-later
//! The Agent as a whole, for its threads: `src/daemon/daemon-service-rust.c`, and functions of
//! `src/libnetdata/worker_utilization/worker_utilization.c`, `src/streaming/stream-control.c` and
//! `src/database/sqlite/sqlite_metadata.c`. The caller may hold locks of its own component: none of them waits for one.
use super::*;

/// What a thread works for. The Agent stops one after the other when it ends, and waits for their threads.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Service {
    /// The alerts.
    Health,
}

unsafe extern "C" {
    /// Whether a thread of the service goes on. From the first call on, the Agent waits for the calling thread when it stops the
    /// service. Later calls take no lock.
    pub fn nd_agent_service_goes_on(service: Service) -> bool;

    /// Whether the Agent ends, or the calling thread was told to. Takes no lock.
    pub fn nd_agent_ends() -> bool;

    /// Whether the health thread may work: not while higher tiers are filled, or people make many queries. Takes no lock.
    pub fn stream_control_health_should_be_running() -> bool;

    /// Gives the calling thread a name in the statistics of the Agent's threads. Does nothing when it has one, or when there are no
    /// such statistics.
    ///
    /// `name` ends with a NUL. Takes the lock of the statistics inside.
    pub fn worker_register(name: *const c_char);

    /// Names a job of the calling thread. `job` is below 50. Does nothing when the thread has no name.
    ///
    /// `name` ends with a NUL. Takes the lock of the statistics inside.
    pub fn worker_register_job_name(job: usize, name: *const c_char);

    /// The end of `worker_register`. Does nothing without it. Takes the lock of the statistics inside.
    pub fn worker_unregister();

    /// The calling thread now does this job. Does nothing when the thread has no name. Takes no lock.
    pub fn worker_is_busy(job: usize);

    /// The calling thread now waits. The same.
    pub fn worker_is_idle();

    /// Whether METASYNC, the thread that writes to the Agent's database for others, takes work. Takes no lock.
    pub fn metadata_is_running() -> bool;

    /// Asks METASYNC to save soon what the alerts have for the database. Takes the lock of its queue inside.
    pub fn commit_alert_transitions();
}
