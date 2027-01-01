// SPDX-License-Identifier: GPL-3.0-or-later
//! FreeBSD, macOS and Windows have no Functions of their own here, and no files to read.

use std::time::Duration;

use nd_collect::Setup;

pub struct Functions;

impl Functions {
    pub fn new(_: &Setup) -> Self {
        Self
    }
    pub fn sample(&mut self, _: Duration) {}
    pub fn tables(&self, _: &Setup, _now: i64) -> Vec<(&'static str, Vec<u8>)> {
        Vec::new()
    }
}

pub fn cost_of_files() {}
