//! The field names of the `fields` operation, read on the engine's worker
//! pool: per file the names its metadata (and the scan of its tail) holds,
//! tallied per worker with the services whose files carry each name, and
//! the workers' tallies merged once every file is read.
//!
//! A file's names are read in one walk of each part's schema tree, its
//! paths rendered into one buffer (a parent precedes its children), and
//! added to the worker's tally by reference: a name already tallied costs
//! no allocation. What a name gets is the rule of [`read_fields`]: the
//! paths of the part's leaves that carry storage stats, each with the
//! highest tier its leaves give it and the kinds of every leaf at that
//! path; a tail's names with their tiers and no kinds.

use std::collections::BTreeMap;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use rustc_hash::FxHashMap;
use tokio_util::sync::CancellationToken;

use super::Source;
use super::fileset::{FileField, FileSource, ReadFieldsError};
use super::workers::{Job, Pool, Taken, Units, lock, panic_message};

/// One name of the files read: the highest tier and the kinds any of them
/// gives it, and in how many services' files it appears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TalliedField {
    pub name: String,
    pub tier: sfst::FieldTier,
    pub kinds: sfst::ValueKinds,
    pub services: usize,
}

/// The names of a call's files.
#[derive(Debug)]
pub struct FieldsTally {
    /// In no particular order.
    pub fields: Vec<TalliedField>,
    /// The services of the files read.
    pub services: usize,
    /// Files whose names could not be read, by index of description, with
    /// why; none of their names is tallied.
    pub failed: Vec<(usize, String)>,
}

#[derive(Debug, thiserror::Error)]
pub enum FieldsError {
    #[error("the call was cancelled")]
    Cancelled,
}

/// Tally the names of `sources`, each the call's index of its description,
/// the number of its service (services numbered from 0), and the file made
/// readable; on the engine's worker pool, a file per unit.
pub fn tally_fields(
    sources: Vec<(usize, usize, FileSource)>,
    cancel: &CancellationToken,
) -> Result<FieldsTally, FieldsError> {
    let mut tally = Tally::default();
    if !sources.is_empty() {
        let threads = Pool::shared().threads();
        let mut workers = Vec::with_capacity(threads);
        for _ in 0..threads {
            workers.push(Mutex::new(Worker::default()));
        }
        let total = sources.len();
        let job = Arc::new(FieldsJob {
            sources,
            workers,
            cancel: cancel.clone(),
            units: Units::new(total),
        });
        Pool::shared().submit(Arc::clone(&job) as Arc<dyn Job>);
        job.units.wait();
        if cancel.is_cancelled() {
            return Err(FieldsError::Cancelled);
        }
        for worker in &job.workers {
            let worker = std::mem::take(&mut *lock(worker));
            tally.merge(worker.tally);
        }
    }

    let mut fields = Vec::with_capacity(tally.names.len());
    for (name, found) in tally.names {
        fields.push(TalliedField {
            name,
            tier: found.tier,
            kinds: found.kinds,
            services: count_bits(&found.services),
        });
    }
    let mut failed = tally.failed;
    failed.sort_by_key(|(i, _)| *i);
    Ok(FieldsTally {
        fields,
        services: count_bits(&tally.services),
        failed,
    })
}

/// The fields of a file, from the metadata at the front of each indexed
/// part (no position bitmap, no row) and the scan of its tail, sorted by
/// name.
pub fn read_fields(file: &FileSource) -> Result<Vec<FileField>, ReadFieldsError> {
    let mut names = FileNames::default();
    names.read(file)?;
    let mut fields: BTreeMap<&str, (sfst::FieldTier, sfst::ValueKinds)> = BTreeMap::new();
    for found in &names.found {
        let entry = fields
            .entry(names.name(found))
            .or_insert((found.tier, sfst::ValueKinds::default()));
        entry.0 = entry.0.max(found.tier);
        entry.1 = entry.1.union(found.kinds);
    }
    let mut out = Vec::with_capacity(fields.len());
    for (name, (tier, kinds)) in fields {
        out.push(FileField {
            name: name.to_string(),
            tier,
            kinds,
        });
    }
    Ok(out)
}

/// Set bit `n` of a set of service numbers.
fn set_bit(bits: &mut Vec<u64>, n: usize) {
    let word = n / 64;
    if bits.len() <= word {
        bits.resize(word + 1, 0);
    }
    bits[word] |= 1 << (n % 64);
}

/// Add the set `from` to the set `into`.
fn or_bits(into: &mut Vec<u64>, from: &[u64]) {
    if into.len() < from.len() {
        into.resize(from.len(), 0);
    }
    for (word, bits) in into.iter_mut().zip(from) {
        *word |= bits;
    }
}

fn count_bits(bits: &[u64]) -> usize {
    let mut n = 0;
    for word in bits {
        n += word.count_ones() as usize;
    }
    n
}

/// What one name gets from the files read.
struct NameTally {
    tier: sfst::FieldTier,
    kinds: sfst::ValueKinds,
    /// A bit per service number.
    services: Vec<u64>,
}

#[derive(Default)]
struct Tally {
    names: FxHashMap<String, NameTally>,
    /// A bit per service number of a file read.
    services: Vec<u64>,
    failed: Vec<(usize, String)>,
}

impl Tally {
    fn add(&mut self, name: &str, tier: sfst::FieldTier, kinds: sfst::ValueKinds, service: usize) {
        let found = match self.names.get_mut(name) {
            Some(found) => found,
            None => self.names.entry(name.to_string()).or_insert(NameTally {
                tier,
                kinds: sfst::ValueKinds::default(),
                services: Vec::new(),
            }),
        };
        found.tier = found.tier.max(tier);
        found.kinds = found.kinds.union(kinds);
        set_bit(&mut found.services, service);
    }

    fn merge(&mut self, other: Tally) {
        for (name, theirs) in other.names {
            match self.names.get_mut(&name) {
                Some(mine) => {
                    mine.tier = mine.tier.max(theirs.tier);
                    mine.kinds = mine.kinds.union(theirs.kinds);
                    or_bits(&mut mine.services, &theirs.services);
                }
                None => {
                    self.names.insert(name, theirs);
                }
            }
        }
        or_bits(&mut self.services, &other.services);
        self.failed.extend(other.failed);
    }
}

/// A worker's tally, and the buffers it reads each file's names into.
#[derive(Default)]
struct Worker {
    tally: Tally,
    names: FileNames,
}

/// One name of a part, as a part gives it.
struct Found {
    /// Where the name is in [`FileNames::text`].
    name: Range<usize>,
    tier: sfst::FieldTier,
    kinds: sfst::ValueKinds,
}

/// One leaf of a part's tree: its path in [`FileNames::text`], its kind,
/// and its tier when it carries storage stats.
struct Leaf {
    path: Range<usize>,
    kind: sfst::ValueKind,
    tier: Option<sfst::FieldTier>,
}

/// The names of one file, read part by part into reused buffers.
#[derive(Default)]
struct FileNames {
    text: String,
    /// Per node of the tree being read, its path in `text`.
    spans: Vec<Range<usize>>,
    leaves: Vec<Leaf>,
    found: Vec<Found>,
}

impl FileNames {
    fn name(&self, found: &Found) -> &str {
        &self.text[found.name.clone()]
    }

    /// Read every part of `file`; on an error nothing read is to be used.
    fn read(&mut self, file: &FileSource) -> Result<(), ReadFieldsError> {
        self.text.clear();
        self.found.clear();
        for part in &file.indexed {
            // Declared outside the match: the reader borrows the image, which
            // borrows the open file.
            let opened;
            let image;
            let meta = match &part.source {
                Source::File(path) => {
                    opened = std::fs::File::open(path).map_err(|error| ReadFieldsError::Open {
                        path: path.display().to_string(),
                        error,
                    })?;
                    image = chunk_file::Image::read(&opened).map_err(|error| {
                        ReadFieldsError::Open {
                            path: path.display().to_string(),
                            error,
                        }
                    })?;
                    sfst::MetaReader::open_bytes(chunk_file::Bytes::from(&image))?
                }
                Source::Memory(bytes) => sfst::MetaReader::open(bytes)?,
            };
            self.add_tree(&meta.metadata()?.tree);
        }
        if let Some(tail) = &file.tail {
            let scan = tail.scan(false)?;
            for field in scan.field_table().iter() {
                let start = self.text.len();
                self.text.push_str(&field.name);
                self.found.push(Found {
                    name: start..self.text.len(),
                    tier: field.tier,
                    kinds: sfst::ValueKinds::default(),
                });
            }
        }
        Ok(())
    }

    /// The names of one part's tree: the paths of its leaves with storage
    /// stats, each with the highest of their tiers and the kinds of every
    /// leaf at the path (the field table and the leaf kinds of the tree).
    fn add_tree(&mut self, tree: &sfst::SchemaTree) {
        self.spans.clear();
        self.leaves.clear();
        for (_, node) in tree.iter() {
            let start = self.text.len();
            if let Some(edge) = &node.edge {
                // A decoded tree is validated: a parent precedes its children.
                let parent = self.spans[edge.parent as usize].clone();
                let parent_empty = parent.is_empty();
                self.text.extend_from_within(parent);
                match &edge.step {
                    sfst::Step::Field(name) => {
                        if !parent_empty {
                            self.text.push('.');
                        }
                        self.text.push_str(name);
                    }
                    sfst::Step::ArrayElem => self.text.push_str("[]"),
                }
            }
            let path = start..self.text.len();
            self.spans.push(path.clone());
            if node.kind.is_leaf() {
                self.leaves.push(Leaf {
                    path,
                    kind: node.kind,
                    tier: node.leaf.map(|stats| stats.tier),
                });
            }
        }

        let text = &self.text;
        self.leaves
            .sort_by(|a, b| text[a.path.clone()].cmp(&text[b.path.clone()]));
        let mut i = 0;
        while i < self.leaves.len() {
            let path = &text[self.leaves[i].path.clone()];
            let mut tier: Option<sfst::FieldTier> = None;
            let mut kinds = sfst::ValueKinds::default();
            let mut j = i;
            while j < self.leaves.len() && &text[self.leaves[j].path.clone()] == path {
                let leaf = &self.leaves[j];
                kinds.insert(leaf.kind);
                if let Some(t) = leaf.tier {
                    tier = Some(tier.map_or(t, |old| old.max(t)));
                }
                j += 1;
            }
            if let Some(tier) = tier {
                self.found.push(Found {
                    name: self.leaves[i].path.clone(),
                    tier,
                    kinds,
                });
            }
            i = j;
        }
    }
}

/// One call's files on the worker pool: a unit per file.
struct FieldsJob {
    sources: Vec<(usize, usize, FileSource)>,
    workers: Vec<Mutex<Worker>>,
    cancel: CancellationToken,
    units: Units,
}

impl Job for FieldsJob {
    fn take(&self) -> Option<Taken> {
        self.units.take(&self.cancel)
    }

    fn run(&self, unit: usize, worker: usize) {
        if !self.cancel.is_cancelled() {
            let (index, service, source) = &self.sources[unit];
            let mut worker = lock(&self.workers[worker]);
            let Worker { tally, names } = &mut *worker;
            match catch_unwind(AssertUnwindSafe(|| names.read(source))) {
                Ok(Ok(())) => {
                    set_bit(&mut tally.services, *service);
                    for found in &names.found {
                        tally.add(names.name(found), found.tier, found.kinds, *service);
                    }
                }
                Ok(Err(e)) => tally.failed.push((*index, e.to_string())),
                Err(payload) => tally.failed.push((
                    *index,
                    format!("reading it panicked: {}", panic_message(&*payload)),
                )),
            }
        }
        self.units.finish();
    }
}

#[cfg(test)]
mod tests;
