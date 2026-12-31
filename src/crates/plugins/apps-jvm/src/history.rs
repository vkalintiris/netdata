// SPDX-License-Identifier: GPL-3.0-or-later
//! Which JVM writes which charts.
//!
//! The charts of a JVM are keyed by its service or container when it is proven to be the only
//! main process of it, so a restart continues them; otherwise by the process, once it was seen in
//! three collections. The number of JVMs with charts, and of new keys in an hour, is bounded: a
//! host that starts short-lived JVMs all day must not fill the database.

use std::time::Duration;

use crate::charts::{ChartDef, PER_JVM, STARTED};
use crate::identity::{Key, Labels, Role, process_key};
use crate::perfdata::Reading;
use crate::report::Chart;
use crate::source::Owner;

pub const MAX_HISTORIES: usize = 64;
const MAX_NEW_PER_HOUR: usize = 128;
const HOUR: Duration = Duration::from_secs(3600);
/// Collections a process must be seen in before it gets charts of its own.
pub const SIGHTINGS: u32 = 3;

/// One JVM of this collection.
pub struct Candidate {
    pub owner: Owner,
    pub role: Role,
    pub sightings: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Admission {
    Admitted,
    Observing,
    #[default]
    Uncertain,
    Limited,
    AwaitingRead,
}

struct History {
    key: Key,
    /// `None` once the owner turned out to be part of something else.
    owner: Option<Owner>,
    labels: Labels,
    /// Bit `i` set: chart `PER_JVM[i]` is defined.
    defined: u8,
    /// Bit `i` set: counter `i` was sent for this process.
    rates: u8,
}

pub struct Selection {
    pub admission: Admission,
    pub key: Option<Key>,
    history: Option<usize>,
}

/// What [`Histories::publish`] wrote.
pub struct Published {
    pub charts: Vec<Chart>,
    /// A counter was sent for the first time, so there is no rate of it yet.
    pub baseline: bool,
}

pub struct Histories {
    boot_id: String,
    clock_ticks: u64,
    list: Vec<History>,
    /// When each recently admitted key was last admitted.
    admitted: Vec<(Key, Duration)>,
}

impl Histories {
    pub fn new(boot_id: String, clock_ticks: u64) -> Histories {
        Histories {
            boot_id,
            clock_ticks,
            list: Vec::new(),
            admitted: Vec::new(),
        }
    }

    fn of_owner(&self, owner: Owner) -> Option<usize> {
        self.list.iter().position(|h| h.owner == Some(owner))
    }

    /// This JVM has charts already.
    pub fn holds(&self, candidate: &Candidate) -> bool {
        self.of_owner(candidate.owner).is_some()
    }

    /// Ends the histories whose JVMs are gone, given every JVM of a complete collection.
    pub fn retire(&mut self, candidates: &[Candidate]) -> Vec<Chart> {
        // release first, so that a successor can claim the key whatever the order
        for candidate in candidates.iter().filter(|c| c.role.primary) {
            if let Some(history) = self
                .of_owner(candidate.owner)
                .and_then(|i| self.list.get_mut(i))
            {
                if !history.key.starts_with('p') && !candidate.role.claims(&history.key) {
                    history.owner = None;
                }
            }
        }

        let kept: Vec<bool> = self
            .list
            .iter()
            .map(|history| {
                candidates.iter().any(|c| {
                    history.owner == Some(c.owner)
                        || (c.role.claims(&history.key) && self.of_owner(c.owner).is_none())
                })
            })
            .collect();
        let mut kept = kept.into_iter();
        let mut charts = Vec::new();
        self.list.retain(|history| {
            let keep = kept.next().unwrap_or(true);
            if !keep {
                let defined = PER_JVM.iter().enumerate();
                charts.extend(
                    defined
                        .filter(|(i, _)| history.defined & (1 << i) != 0)
                        .map(|(_, def)| Chart {
                            def,
                            jvm: Some(history.key.clone()),
                            define: true,
                            obsolete: true,
                            labels: Vec::new(),
                            values: Vec::new(),
                            read_at: None,
                        }),
                );
            }
            keep
        });
        charts
    }

    fn admit_key(&mut self, key: &str, now: Duration) -> bool {
        self.admitted
            .retain(|(_, at)| now.saturating_sub(*at) < HOUR);
        if let Some(entry) = self.admitted.iter_mut().find(|(k, _)| k == key) {
            entry.1 = now;
            return true;
        }
        if self.admitted.len() >= MAX_NEW_PER_HOUR {
            return false;
        }
        self.admitted.push((key.to_owned(), now));
        true
    }

    /// Finds or creates the history of `candidates[index]`. `readable` says that there is a
    /// reading to publish: nothing is created without one.
    pub fn select(
        &mut self,
        candidates: &[Candidate],
        index: usize,
        complete: bool,
        readable: bool,
        now: Duration,
    ) -> Selection {
        let none = |admission, key| Selection {
            admission,
            key,
            history: None,
        };
        let Some(candidate) = candidates.get(index) else {
            return none(Admission::Uncertain, None);
        };
        let role = &candidate.role;
        let read_or = |admission| {
            if readable {
                Admission::Admitted
            } else {
                admission
            }
        };

        if let Some(at) = self.of_owner(candidate.owner) {
            let Some(history) = self.list.get(at) else {
                return none(Admission::Uncertain, None);
            };
            // without the evidence of its unit, the unit's history is not written
            if !history.key.starts_with('p') && !role.claims(&history.key) {
                return none(Admission::Uncertain, None);
            }
            return Selection {
                admission: read_or(Admission::AwaitingRead),
                key: Some(history.key.clone()),
                history: readable.then_some(at),
            };
        }

        let stable = role.unit.as_ref().filter(|unit| {
            role.primary && complete && {
                let previous = self.list.iter().find(|h| h.key == **unit);
                // even a JVM that cannot be read contests the key
                !candidates.iter().enumerate().any(|(i, other)| {
                    let holds = previous.is_some_and(|p| p.owner == Some(other.owner));
                    i != index && (other.role.claims(unit) || holds)
                })
            }
        });
        let key = match stable {
            Some(unit) => unit.clone(),
            None if candidate.sightings < SIGHTINGS => {
                let admission = if role.primary {
                    Admission::Uncertain
                } else {
                    Admission::Observing
                };
                return none(admission, None);
            }
            None if self.boot_id.is_empty() => return none(Admission::Uncertain, None),
            None => process_key(&self.boot_id, candidate.owner),
        };
        if !readable {
            return none(Admission::AwaitingRead, Some(key));
        }

        let at = match self.list.iter().position(|h| h.key == key) {
            Some(at) => at,
            None => {
                if self.list.len() >= MAX_HISTORIES || !self.admit_key(&key, now) {
                    return none(Admission::Limited, Some(key));
                }
                self.list.push(History {
                    key: key.clone(),
                    owner: None,
                    labels: Labels::default(),
                    defined: 0,
                    rates: 0,
                });
                self.list.len() - 1
            }
        };
        if let Some(history) = self.list.get_mut(at) {
            history.owner = Some(candidate.owner);
            history.rates = 0;
        }
        Selection {
            admission: Admission::Admitted,
            key: Some(key),
            history: Some(at),
        }
    }

    /// The charts of an admitted selection for one reading.
    pub fn publish(
        &mut self,
        selection: &Selection,
        reading: &Reading,
        labels: Labels,
    ) -> Published {
        let clock_ticks = self.clock_ticks;
        let Some(history) = selection.history.and_then(|i| self.list.get_mut(i)) else {
            return Published {
                charts: Vec::new(),
                baseline: false,
            };
        };
        let relabel = history.labels != labels;
        let started = history
            .owner
            .map(|o| o.start_ticks.saturating_mul(1000) / clock_ticks.max(1));

        let mut charts = Vec::new();
        for (bit, def) in PER_JVM.iter().enumerate() {
            let values = values(def, reading, started);
            let known = history.defined & (1 << bit) != 0;
            if values.is_empty() && !(known && relabel) {
                continue;
            }
            charts.push(Chart {
                def,
                jvm: Some(history.key.clone()),
                define: !known || relabel,
                obsolete: false,
                labels: chart_labels(&history.key, &labels),
                values,
                read_at: None,
            });
            history.defined |= 1 << bit;
        }
        let counters = [
            reading.young_collections,
            reading.full_collections,
            reading.g1_concurrent_phases,
        ];
        let rates = counters
            .iter()
            .enumerate()
            .filter(|(_, c)| c.value().is_some())
            .fold(0, |bits, (i, _)| bits | (1 << i));
        let baseline = rates & !history.rates != 0;
        history.rates |= rates;
        history.labels = labels;
        Published { charts, baseline }
    }

    /// The contexts of the charts that exist for this key.
    pub fn contexts(&self, key: &str) -> Vec<&'static str> {
        let Some(history) = self.list.iter().find(|h| h.key == key) else {
            return Vec::new();
        };
        PER_JVM
            .iter()
            .enumerate()
            .filter(|(i, _)| history.defined & (1 << i) != 0)
            .map(|(_, def)| def.context)
            .collect()
    }
}

fn values(def: &ChartDef, reading: &Reading, started: Option<u64>) -> Vec<(&'static str, u64)> {
    let signals: &[_] = match def.name {
        "heap_used" => &[reading.heap_used_bytes],
        "collections" => &[reading.young_collections, reading.full_collections],
        "g1_concurrent_phases" => &[reading.g1_concurrent_phases],
        "platform_threads" => &[reading.live_threads],
        "classes_loaded" => &[reading.loaded_classes],
        _ => &[],
    };
    if *def == STARTED {
        return def
            .dimensions
            .iter()
            .zip(started)
            .map(|(d, v)| (d.name, v))
            .collect();
    }
    def.dimensions
        .iter()
        .zip(signals)
        .filter_map(|(dimension, signal)| Some((dimension.name, signal.value()?)))
        .collect()
}

fn chart_labels(key: &str, labels: &Labels) -> Vec<(&'static str, String)> {
    let mut all = vec![("jvm_id", key.to_owned())];
    let optional = [
        ("jvm_name", &labels.jvm_name),
        ("service_name", &labels.service_name),
        ("container_name", &labels.container_name),
        ("image", &labels.image),
    ];
    all.extend(
        optional
            .into_iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(name, value)| (name, value.clone())),
    );
    all
}

#[cfg(test)]
mod tests;
