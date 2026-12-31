// SPDX-License-Identifier: GPL-3.0-or-later
//! In place of `jvm.rs` where the library `apps-jvm` cannot look into Java virtual machines: there are none here.

use nd_plugin::{Cx, Function, Plugin};

use crate::{scan::Scanner, system::System};

pub enum Jvm {}

impl Jvm {
    pub fn start(_plugin: &Plugin) -> Option<Self> {
        None
    }

    pub fn function(&self) -> Function {
        match *self {}
    }

    pub fn update(&mut self, _cx: &Cx<'_>, _system: &mut impl System, _scanner: &Scanner) {
        match *self {}
    }
}
