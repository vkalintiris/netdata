// SPDX-License-Identifier: GPL-3.0-or-later
//! The bytes of the counters and of their names, and when they are read.

use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use nd_base::lock;
use nd_perfdata::{Block, Names};

use super::Object;
use crate::Failure;

/// Where the bytes of the performance data come from.
pub trait Source: Send + Sync {
    /// Fills `into` with one data block that has the objects of these numbers. One that the machine lacks is not in it.
    fn data(&self, objects: &[u32], into: &mut Vec<u8>) -> io::Result<()>;
    /// The table of numbers and English names. Reading it makes Windows load its providers again.
    fn names(&self) -> io::Result<Vec<u8>>;
}

/// Names are read again for something that is missing, but not more often than this.
const NAMES_AGE: Duration = Duration::from_secs(60);

/// The counters of one machine, and the names that all modules share.
pub struct Perflib {
    source: Box<dyn Source>,
    names: Mutex<Option<(Arc<Names>, Duration)>>,
}

impl Perflib {
    pub fn new(source: impl Source + 'static) -> Arc<Self> {
        Arc::new(Self {
            source: Box::new(source),
            names: Mutex::new(None),
        })
    }

    /// What a module reads at each tick. Each [`Reader`](super::Reader) of it needs its object in this list.
    pub fn query(self: &Arc<Self>, objects: &[&Object]) -> Query {
        Query {
            perflib: self.clone(),
            objects: objects.iter().map(|object| object.name).collect(),
            data: Vec::new(),
        }
    }

    /// The names; with `again` they are read anew if those there are old enough.
    fn names(&self, now: Duration, again: bool) -> io::Result<Arc<Names>> {
        let mut kept = lock(&self.names);
        if let Some((names, read_at)) = &*kept
            && !(again && now.saturating_sub(*read_at) >= NAMES_AGE)
        {
            return Ok(names.clone());
        }
        let names = Arc::new(Names::parse(&self.source.names()?));
        *kept = Some((names.clone(), now));
        Ok(names)
    }
}

/// The objects of one module.
pub struct Query {
    perflib: Arc<Perflib>,
    objects: Vec<&'static str>,
    /// Kept between the reads.
    data: Vec<u8>,
}

impl Query {
    /// One snapshot of all objects. `now` is [`Tick::uptime`](crate::Tick::uptime).
    pub fn read(&mut self, now: Duration) -> Result<Snapshot<'_>, Failure> {
        let numbers_of = |names: &Names, objects: &[&str]| -> Vec<u32> {
            objects
                .iter()
                .filter_map(|name| names.number(name))
                .collect()
        };
        let mut names = self.perflib.names(now, false)?;
        let mut numbers = numbers_of(&names, &self.objects);
        if numbers.len() < self.objects.len() {
            names = self.perflib.names(now, true)?;
            numbers = numbers_of(&names, &self.objects);
        }
        if !names.is_english() {
            return Err(Failure::Skip(
                "the names of the performance counters cannot be read".into(),
            ));
        }
        if numbers.is_empty() {
            return Ok(Snapshot { block: None, names });
        }
        self.perflib.source.data(&numbers, &mut self.data)?;
        let block = Block::parse(&self.data)?;
        // An object with a number that is not there: its provider may have to be loaded again
        let is_missing = |name: &&str| matches!(block.object(&names, name), Ok(None));
        if self.objects.iter().any(is_missing) {
            // for the next time
            self.perflib.names(now, true)?;
        }
        Ok(Snapshot {
            block: Some(block),
            names,
        })
    }
}

/// What one read gave.
pub struct Snapshot<'a> {
    /// None when no object has a name here.
    pub(super) block: Option<Block<'a>>,
    pub(super) names: Arc<Names>,
}

impl From<nd_perfdata::Error> for Failure {
    fn from(error: nd_perfdata::Error) -> Self {
        Self::Skip(error.to_string())
    }
}
