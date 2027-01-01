// SPDX-License-Identifier: GPL-3.0-or-later
//! The query of Windows.

use std::io;

use nd_sys::windows::PdhCounters;

use super::{COUNTERS, Query, Rows, Smb};
use crate::modules::windows::{Collector, Env, ModuleDef, windows_module};
use crate::{Failure, Module};

pub(super) const MODULE: ModuleDef = windows_module::<SmbShares>("PerflibSMB");

struct SmbShares;

impl Collector for SmbShares {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let open = || {
            let query = PdhCounters::open("SMB Server Shares", &COUNTERS)?;
            Ok::<Box<dyn Query>, io::Error>(Box::new(query))
        };
        Ok(Box::new(Smb::new(env, Box::new(open))))
    }
}

impl Query for PdhCounters {
    fn read(&mut self) -> io::Result<Rows> {
        PdhCounters::read(self)
    }
}
