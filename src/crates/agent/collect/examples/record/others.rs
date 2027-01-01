// SPDX-License-Identifier: GPL-3.0-or-later
//! FreeBSD, macOS and Windows: there are no files to read, and only macOS has a Function of its own.

use std::time::Duration;

use nd_collect::Setup;

pub struct Functions;

impl Functions {
    pub fn new(_: &Setup) -> Self {
        Self
    }
    pub fn sample(&mut self, _: Duration) {}
    #[cfg(target_os = "macos")]
    pub fn tables(&self, setup: &Setup, now: i64) -> Vec<(&'static str, Vec<u8>)> {
        let sensors = nd_collect::modules::macos::sensors::table(setup, "compare", now);
        vec![("sensors", sensors)]
    }
    #[cfg(not(target_os = "macos"))]
    pub fn tables(&self, _: &Setup, _now: i64) -> Vec<(&'static str, Vec<u8>)> {
        Vec::new()
    }
}

pub fn cost_of_files() {}
