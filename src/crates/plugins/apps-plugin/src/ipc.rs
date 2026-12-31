// SPDX-License-Identifier: GPL-3.0-or-later
//! What the two services over `netipc` have in common: `cgroups-lookup` of the daemon, which this plugin asks, and
//! `apps-lookup`, which it offers.

use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

use nd_plugin::Environment;
use netipc::protocol::{PROFILE_BASELINE, PROFILE_SHM_FUTEX, PROFILE_SHM_HYBRID};
use twox_hash::XxHash3_64;

use crate::caller::Directory;

pub const PROFILES: u32 = PROFILE_BASELINE | PROFILE_SHM_HYBRID | PROFILE_SHM_FUTEX;
pub const PREFERRED_PROFILE: u32 = PROFILE_SHM_FUTEX;

/// Where the services are, and what their users have to know.
#[derive(Clone, Debug)]
pub struct Endpoint {
    /// The directory of the sockets.
    pub directory: Directory,
    pub token: u64,
}

impl Endpoint {
    /// As the daemon tells its plugins. None when we were not started by one.
    pub fn of(environment: &Environment) -> Option<Self> {
        let path = environment.get("NETDATA_RUN_DIR")?;
        let token = token(environment.get("NETDATA_INVOCATION_ID")?)?;
        let directory = Directory::open(path.as_ref())
            .inspect_err(|error| tracing::warn!("cannot use the directory '{path}': {error}"))
            .ok()?;
        Some(Self { directory, token })
    }
}

/// The hash of the invocation id, which only the daemon and what it starts know. None if it is no UUID.
fn token(invocation: &str) -> Option<u64> {
    let digits: String = invocation.chars().filter(|c| *c != '-').collect();
    if digits.len() != 32 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let id = u128::from_str_radix(&digits, 16).ok()?;
    Some(XxHash3_64::oneshot(&id.to_be_bytes()))
}

const BOUNDS_MS: [u64; 7] = [1, 5, 10, 50, 100, 500, 1000];

/// How long requests took: each one is counted once, at the first bound that it did not pass.
#[derive(Debug, Default)]
pub struct Latency([AtomicU64; 8]);

impl Latency {
    pub fn observe(&self, took: Duration) {
        let passed = |bound: &u64| took > Duration::from_millis(*bound);
        let place = BOUNDS_MS.iter().take_while(|bound| passed(bound)).count();
        if let Some(count) = self.0.get(place) {
            count.fetch_add(1, Relaxed);
        }
    }

    pub fn counts(&self) -> [u64; 8] {
        self.0.each_ref().map(|count| count.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_that_of_the_daemon() {
        // XXH3_64bits() of the C library
        assert_eq!(token(&"0".repeat(32)), Some(15034821391391295848));
        assert_eq!(
            token("01234567-89AB-CDEF-0123-456789abcdef"),
            Some(2806489347123921551)
        );
        for bad in ["", "0123", &"g".repeat(32), &"0".repeat(33)] {
            assert_eq!(token(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_request_is_counted_at_its_bound() {
        let latency = Latency::default();
        for microseconds in [0, 1000, 1001, 50_000, 1_000_001] {
            latency.observe(Duration::from_micros(microseconds));
        }
        assert_eq!(latency.counts(), [2, 1, 0, 1, 0, 0, 0, 1]);
    }
}
