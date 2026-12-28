// SPDX-License-Identifier: GPL-3.0-or-later
//! The Agent as a whole, for the threads that work in it: whether they go on, and what they do.
use crate::sys::services as sys;
use std::{ffi::CStr, marker::PhantomData};

pub use sys::Service;

/// Whether a thread of the service goes on. From the first call on, the Agent waits for the calling thread when it stops the
/// service, so only a thread that ends soon after `false` may ask.
pub fn goes_on(service: Service) -> bool {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_service_goes_on(service) }
}

/// Whether the Agent ends, or the calling thread was told to end. Then nothing long may begin.
pub fn agent_ends() -> bool {
    // SAFETY: it has no conditions.
    unsafe { sys::nd_agent_ends() }
}

/// Whether the alerts have to wait: higher tiers are being filled, or people make many queries.
pub fn alerts_have_to_wait() -> bool {
    // SAFETY: it has no conditions.
    !unsafe { sys::stream_control_health_should_be_running() }
}

/// Whether METASYNC takes work: the thread that writes to the Agent's database for others.
pub fn metasync_runs() -> bool {
    // SAFETY: it has no conditions.
    unsafe { sys::metadata_is_running() }
}

/// Asks METASYNC to save soon what the alerts have for the database.
pub fn wake_metasync() {
    // SAFETY: it has no conditions.
    unsafe { sys::commit_alert_transitions() }
}

/// The name of a thread in the statistics of the Agent's threads, which the dashboard shows.
///
/// Invariant: it belongs to the thread that has it.
pub struct Worker(PhantomData<*mut ()>);

impl Worker {
    /// Names the calling thread. The number of a job, for [`busy`], is its place in `jobs`.
    pub fn new(name: &CStr, jobs: &[&CStr]) -> Self {
        // SAFETY: the texts are valid for the calls.
        unsafe {
            sys::worker_register(name.as_ptr());
            for (number, job) in jobs.iter().enumerate() {
                sys::worker_register_job_name(number, job.as_ptr());
            }
        }
        Self(PhantomData)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // SAFETY: it has no conditions, and this is the thread that has the name.
        unsafe { sys::worker_unregister() }
    }
}

/// The calling thread now does this job of its [`Worker`]. Without one it does nothing.
pub fn busy(job: usize) {
    // SAFETY: it has no conditions.
    unsafe { sys::worker_is_busy(job) }
}

/// The calling thread now waits.
pub fn idle() {
    // SAFETY: it has no conditions.
    unsafe { sys::worker_is_idle() }
}
