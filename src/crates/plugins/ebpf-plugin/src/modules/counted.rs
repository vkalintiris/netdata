// SPDX-License-Identifier: GPL-3.0-or-later
//! Modules whose programs only count: one map with totals of the host, and one with a row for each process. Such a module is a [`Counted`]
//! and its charts, no code.

use nd_plugin::{ChartDef, Charts, Cx, Env, Failure, Instance, Module};

use crate::{
    Shared,
    owners::Defs,
    per_process::PerProcess,
    process_rows::{Layout, Rows},
    programs::{Opened, Subject, unread},
};

/// `H` counters of the host and `N` of each process, whose rows have `WORDS` words.
pub struct Counted<const H: usize, const WORDS: usize, const N: usize> {
    pub subject: Subject<'static>,
    /// The map with the totals of the host.
    pub totals: &'static str,
    pub host: &'static [ChartDef<Host<H>>],
    pub layout: Layout<WORDS, N>,
    pub defs: Defs<N>,
    /// Drawn only when errors are counted.
    pub host_errors: &'static [ChartDef<Host<H>>],
    pub defs_errors: Defs<N>,
}

/// The totals of the host since the programs were loaded.
#[derive(Clone, Copy, Debug)]
pub struct Host<const H: usize> {
    pub now: [u64; H],
    /// At the reading before.
    pub before: [u64; H],
}

impl<const H: usize> Host<H> {
    /// How much one counter grew between the two readings.
    pub fn grown(&self, counter: usize) -> i64 {
        let at = |totals: &[u64; H]| totals.get(counter).copied().unwrap_or(0);
        at(&self.now).wrapping_sub(at(&self.before)).cast_signed()
    }
}

/// Where the numbers come from: the kernel, or a test.
pub trait Source<const H: usize, const N: usize> {
    fn totals(&mut self) -> Result<[u64; H], Failure>;
    fn rows(&mut self) -> Result<Rows<N>, Failure>;
    /// Takes the rows of ended processes away.
    fn remove(&mut self, processes: &[u32]) -> Result<(), Failure>;
}

struct Kernel<const WORDS: usize, const N: usize> {
    opened: Opened,
    totals: &'static str,
    rows: &'static str,
    layout: Layout<WORDS, N>,
}

impl<const H: usize, const WORDS: usize, const N: usize> Source<H, N> for Kernel<WORDS, N> {
    fn totals(&mut self) -> Result<[u64; H], Failure> {
        self.opened.totals(self.totals)
    }
    fn rows(&mut self) -> Result<Rows<N>, Failure> {
        let rows = self.opened.map(self.rows)?;
        self.layout.read_all(rows).map_err(unread)
    }
    fn remove(&mut self, processes: &[u32]) -> Result<(), Failure> {
        let rows = self.opened.map_mut(self.rows)?;
        self.layout.remove(rows, processes).map_err(unread)
    }
}

impl<const H: usize, const WORDS: usize, const N: usize> Counted<H, WORDS, N> {
    /// Loads the programs and makes the module.
    pub fn start(
        &'static self,
        env: &Env<Shared>,
        name: &'static str,
    ) -> Result<Box<dyn Module>, Failure> {
        let opened = env.shared().open(name, &self.subject)?;
        let source = Kernel {
            opened,
            totals: self.totals,
            rows: self.subject.processes.map_or("", |maps| maps.rows),
            layout: self.layout,
        };
        self.with_source(env, name, Box::new(source))
    }

    pub fn with_source(
        &'static self,
        env: &Env<Shared>,
        name: &'static str,
        source: Box<dyn Source<H, N>>,
    ) -> Result<Box<dyn Module>, Failure> {
        let settings = &env.shared().module(name)?.settings;
        let (mut host, mut defs) = (vec![self.host], vec![&self.defs]);
        if settings.errors {
            host.push(self.host_errors);
            defs.push(&self.defs_errors);
        }
        let host = host
            .into_iter()
            .map(|defs| env.table(defs).charts(Instance::default()));
        let growth = Box::new(|before: &_, now: &_| self.layout.growth(before, now));
        Ok(Box::new(Running {
            env: env.clone(),
            name,
            every: settings.every,
            source,
            before: None,
            host: host.collect(),
            per_process: settings
                .per_process()
                .then(|| PerProcess::new(env, settings, &defs, growth)),
        }))
    }
}

struct Running<const H: usize, const N: usize> {
    env: Env<Shared>,
    name: &'static str,
    every: u32,
    source: Box<dyn Source<H, N>>,
    before: Option<[u64; H]>,
    host: Vec<Charts<Host<H>>>,
    /// None when nobody wants charts for applications or cgroups.
    per_process: Option<PerProcess<N>>,
}

impl<const H: usize, const N: usize> Module for Running<H, N> {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let now = self.source.totals()?;
        let before = self.before.replace(now).unwrap_or(now);
        for charts in &mut self.host {
            charts.update(cx, &Host { now, before });
        }
        if let Some(per_process) = &mut self.per_process {
            let rows = self.source.rows()?;
            let changes = per_process.update(cx, self.env.shared(), &rows);
            self.source.remove(&changes.gone)?;
            let module = self.env.shared().module(self.name)?;
            module.count_rows(rows.len(), changes.new, changes.gone.len());
        }
        Ok(())
    }
}

#[cfg(test)]
pub mod fixture {
    //! Numbers of a test in place of the maps of the kernel.

    use std::{cell::RefCell, rc::Rc};

    use super::*;
    use crate::process_rows::Row;

    #[derive(Clone)]
    pub struct Numbers<const H: usize, const N: usize>(Rc<RefCell<([u64; H], Rows<N>)>>);

    impl<const H: usize, const N: usize> Numbers<H, N> {
        pub fn new() -> Self {
            Self(Rc::new(RefCell::new(([0; H], Rows::new()))))
        }
        pub fn set_totals(&self, totals: [u64; H]) {
            self.0.borrow_mut().0 = totals;
        }
        pub fn set_row(&self, process: u32, command: &str, counts: [u64; N]) {
            let mut name = [0; 16];
            name[..command.len()].copy_from_slice(command.as_bytes());
            self.0.borrow_mut().1.insert(process, Row { name, counts });
        }
        /// The processes that have rows.
        pub fn processes(&self) -> Vec<u32> {
            self.0.borrow().1.keys().copied().collect()
        }
    }

    impl<const H: usize, const N: usize> Source<H, N> for Numbers<H, N> {
        fn totals(&mut self) -> Result<[u64; H], Failure> {
            Ok(self.0.borrow().0)
        }
        fn rows(&mut self) -> Result<Rows<N>, Failure> {
            Ok(self.0.borrow().1.clone())
        }
        fn remove(&mut self, processes: &[u32]) -> Result<(), Failure> {
            let rows = &mut self.0.borrow_mut().1;
            rows.retain(|process, _| !processes.contains(process));
            Ok(())
        }
    }
}
