//! What the logs filter plan reads from one file beyond the trace plan.
//!
//! The logs engine (`sfsq::logs::filter`) resolves each condition of a
//! query to a set of positions per file and combines the sets itself, so
//! that the sets of one key stay apart from the others and the same
//! combination serves the index and the row scan of a WAL tail. The
//! per-field position sets come from the trace plan
//! ([`super::TracePlan`], turned into a [`PositionSet`] with
//! [`super::CompiledTracePlan::into_positions`]); this module adds the set
//! type and one more resolution: the values of one field sorted into
//! classes by a caller's function ([`IndexReader::classify_values`]), which
//! the derived `level` of a log record is made of.

use super::{FieldLocation, IndexReader, KvId, KvIdSet, PosSet, Union};

/// A set of positions of one file (or of one WAL tail, where a position is
/// the row's place in the scan). Every set of one file has the same
/// universe, the file's record count; combining sets of different universes
/// panics.
#[derive(Clone, Debug)]
pub struct PositionSet(PosSet);

impl PositionSet {
    pub(super) fn from_pos_set(set: PosSet) -> Self {
        Self(set)
    }

    pub fn empty(universe: u32) -> Self {
        Self(PosSet::empty(universe))
    }

    /// The positions `lo..hi`.
    pub fn range(lo: u32, hi: u32, universe: u32) -> Self {
        Self(PosSet::range(lo, hi, universe))
    }

    /// The set of `positions`, which must be ascending and below `universe`.
    pub fn from_sorted(positions: Vec<u32>, universe: u32) -> Self {
        Self(PosSet::from_sorted(positions, universe))
    }

    pub fn universe(&self) -> u32 {
        self.0.bitmap.universe_size()
    }

    pub fn and_assign(&mut self, other: &PositionSet) {
        self.0.and_assign(&other.0);
    }

    pub fn or_assign(&mut self, other: &PositionSet) {
        self.0.or_assign(&other.0);
    }

    /// Remove the positions of `other`.
    pub fn and_not_assign(&mut self, other: &PositionSet) {
        self.0.and_not_assign(&other.0);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> u64 {
        self.0.len()
    }

    pub fn contains(&self, position: u32) -> bool {
        self.0.contains(position)
    }

    /// The positions, ascending.
    pub fn to_vec(&self) -> Vec<u32> {
        self.0.iter().collect()
    }
}

/// The values of one field of one file sorted into classes
/// ([`IndexReader::classify_values`]).
#[derive(Debug)]
pub struct ValueClasses {
    /// Per class, the positions holding a value of that class.
    pub classes: Vec<PositionSet>,
    /// The positions holding any value of the field, classified or not.
    pub presence: PositionSet,
}

impl IndexReader<'_> {
    /// Sort the distinct values of `field` into `classes` classes with
    /// `classify` (a value it returns `None` for is in no class), and give
    /// the positions of each class and of the field's presence. A position
    /// with several values of the field is in the class of each.
    ///
    /// Low and mid class fields are answered from their bitmaps; a high
    /// class field walks its whole dictionary and reads the row blocks its
    /// values are in, once for every class together. An absent field gives
    /// empty sets.
    pub fn classify_values(
        &self,
        field: &str,
        classes: usize,
        classify: &mut dyn FnMut(&[u8]) -> Option<usize>,
    ) -> Result<ValueClasses, crate::Error> {
        let total = self.summary().record_count;
        let prefix_len = field.len() + 1;
        let Some(location) = self.locate_field(field) else {
            let mut empty = Vec::with_capacity(classes);
            for _ in 0..classes {
                empty.push(PositionSet::empty(total));
            }
            return Ok(ValueClasses {
                classes: empty,
                presence: PositionSet::empty(total),
            });
        };

        let class_of = |value: &[u8], classify: &mut dyn FnMut(&[u8]) -> Option<usize>| {
            let class = classify(value);
            if let Some(class) = class {
                assert!(class < classes, "class {class} of {classes}");
            }
            class
        };

        match location {
            FieldLocation::Low => {
                let prefix = format!("{field}=");
                let mut unions: Vec<Union> = (0..classes).map(|_| Union::new(total)).collect();
                let mut presence = Union::new(total);
                self.primary
                    .try_for_each_key(prefix.as_bytes(), |kv_bytes, ordinal| {
                        let bv = self.primary.value(ordinal)?;
                        if let Some(class) = class_of(&kv_bytes[prefix_len..], classify) {
                            unions[class].add_value(bv);
                        }
                        presence.add_value(bv);
                        Ok(())
                    })?;
                Ok(finish_unions(unions, presence))
            }
            FieldLocation::Mid(idx) => {
                let chunk = self.sfst.mid_field(idx)?;
                let mut unions: Vec<Union> = (0..classes).map(|_| Union::new(total)).collect();
                let mut presence = Union::new(total);
                chunk.for_each(|kv_bytes, bv| {
                    if let Some(class) = class_of(&kv_bytes[prefix_len..], classify) {
                        unions[class].add_value(bv);
                    }
                    presence.add_value(bv);
                });
                Ok(finish_unions(unions, presence))
            }
            FieldLocation::High(idx) => {
                let hf = self.sfst.high_field(idx)?;
                let base = self.high_kv_id(idx, 0).0;
                let width = hf.len() as u32;
                // One target set per class, the presence last.
                let mut targets: Vec<(KvIdSet, u8)> = (0..=classes)
                    .map(|_| (KvIdSet::new(base, width), 0))
                    .collect();
                for (local, key) in hf.keys().enumerate() {
                    let kv = KvId(base + local as u32);
                    let mask = hf.masks[local];
                    if let Some(class) = class_of(&key[prefix_len..], classify) {
                        targets[class].0.insert(kv);
                        targets[class].1 |= mask;
                    }
                    targets[classes].0.insert(kv);
                    targets[classes].1 |= mask;
                }
                let mut refs = Vec::with_capacity(targets.len());
                for (set, mask) in &targets {
                    refs.push((set, *mask));
                }
                let mut rows_visited = 0u64;
                let mut sets = self
                    .scan_high_multi(&refs, total, u64::MAX, &mut rows_visited)?
                    .expect("an unbounded scan cannot run out of budget");
                let presence = PositionSet(sets.pop().expect("the presence set"));
                Ok(ValueClasses {
                    classes: sets.into_iter().map(PositionSet).collect(),
                    presence,
                })
            }
        }
    }
}

fn finish_unions(unions: Vec<Union<'_>>, presence: Union<'_>) -> ValueClasses {
    let mut classes = Vec::with_capacity(unions.len());
    for union in unions {
        classes.push(PositionSet(union.finish()));
    }
    ValueClasses {
        classes,
        presence: PositionSet(presence.finish()),
    }
}

#[cfg(test)]
mod tests;
