// SPDX-License-Identifier: GPL-3.0-or-later
//! The print spooler of Windows.

use std::ffi::{OsStr, OsString};
use std::io;

use nd_sys::windows::{Printer, printers};

use super::{Job, Printers, Spooler, State};
use crate::modules::windows::{Collector, Env, ModuleDef, windows_module};
use crate::{Failure, Module};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // off, as in C
    enabled: false,
    // it may wait for the spooler
    thread: "P[printers]",
    ..windows_module::<WindowsPrinters>("GetPrinters")
};

struct WindowsPrinters;

impl Collector for WindowsPrinters {
    const EVERY: u32 = 10;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Printers::new(env, Box::new(LocalSpooler))))
    }
}

struct LocalSpooler;

impl Spooler for LocalSpooler {
    fn names(&self) -> io::Result<Vec<OsString>> {
        printers()
    }

    fn printer(&self, name: &OsStr) -> io::Result<Option<State>> {
        let Some(printer) = Printer::open(name)? else {
            return Ok(None);
        };
        let (status, queued) = printer.state()?;
        let jobs = if queued == 0 {
            Ok(Vec::new())
        } else {
            printer.jobs().map(|jobs| {
                let job = |job: &nd_sys::windows::PrintJob| Job {
                    status: job.status,
                    has_status_text: job.has_status_text,
                };
                jobs.iter().map(job).collect()
            })
        };
        Ok(Some(State {
            status,
            queued,
            jobs,
        }))
    }
}
