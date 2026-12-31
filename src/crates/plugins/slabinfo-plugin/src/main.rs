// SPDX-License-Identifier: GPL-3.0-or-later
//! `slabinfo.plugin`: how the kernel uses the caches of its objects, from `/proc/slabinfo`.
//!
//! The file is for root alone, so the program gets the capability `CAP_DAC_READ_SEARCH` from its file.
//!
//! [`slabs`] reads the file and makes one dimension for each cache in three charts. Everything else is `nd-plugin`.

#![forbid(unsafe_code)]

mod slabs;

use nd_plugin::{About, End, run};

/// This plugin takes less than others.
const LONGEST_INTERVAL: u32 = 3599;

const ABOUT: About = About {
    name: "slabinfo.plugin",
    summary: "Memory of the caches of kernel objects, from /proc/slabinfo",
    ..About::DEFAULT
};

fn main() {
    run(&ABOUT, |mut plugin| {
        plugin.arguments(|_, _| Ok(false))?;
        if plugin.update_every > LONGEST_INTERVAL {
            return Err(End::failed(format!(
                "cannot collect every {} seconds, only up to {LONGEST_INTERVAL}",
                plugin.update_every
            )));
        }
        plugin.collect(&[slabs::MODULE], ())
    })
}
