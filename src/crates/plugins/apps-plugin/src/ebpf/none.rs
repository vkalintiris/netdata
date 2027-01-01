// SPDX-License-Identifier: GPL-3.0-or-later
//! In place of `reader.rs` where there is no eBPF plugin.

use super::Available;
use crate::{table::Table, targets::Targets};

#[derive(Clone, Copy, Debug, Default)]
pub struct Seen;

pub struct Ebpf;

impl Ebpf {
    pub fn new() -> Self {
        Self
    }

    pub fn update(&mut self, _table: &mut Table, _apps: &mut Targets) -> Available {
        Available::default()
    }
}
