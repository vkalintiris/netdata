// SPDX-License-Identifier: GPL-3.0-or-later
//! The functions of `sys::retention`, about the data of `fake::storage`.
use super::with;
use std::slice;

agent_functions! { retention:
    fn nd_agent_metrics_are_empty(uuids: *const [u8; 16], count: usize, are_empty: *mut bool) {
        // SAFETY: both have `count` places, as the contract says.
        let places = unsafe {
            slice::from_raw_parts(uuids, count).iter().zip(slice::from_raw_parts_mut(are_empty, count))
        };
        for (uuid, is_empty) in places {
            *is_empty = with(|state| !state.storage.has_samples(uuid));
        }
    }
}
