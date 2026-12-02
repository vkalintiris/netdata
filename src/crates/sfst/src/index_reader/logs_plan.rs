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
//!
//! For the statistics of the logs operations, the counting entry points
//! take a caller's set instead of a [`super::BitmapFilter`]: the position
//! ranges of time edges ([`IndexReader::positions_before`]), a set's count
//! per range ([`PositionSet::range_counts`]) and a field's values counted
//! per range under a set ([`IndexReader::count_values`]).

use super::{BitmapRef, FieldLocation, IndexReader, KvId, KvIdSet, PosSet, Union};
use crate::FieldTier;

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

    /// The number of positions in each of `ranges` (sorted, disjoint
    /// `(start, end)` pairs), in one walk of the set.
    pub fn range_counts(&self, ranges: &[(u32, u32)]) -> Vec<u64> {
        // A full scope leaves the set's own counts: the one-walk count of
        // `and_range_counts`.
        let full = PosSet::full(self.universe());
        full.bitmap
            .and_range_counts(&full.data, &[(self.0.bitmap, &self.0.data)], ranges)
    }
}

/// A field's values counted under a set ([`IndexReader::count_values`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldCounts {
    Counted(ValueCounts),
    /// The field is of high class in this file: its values have no position
    /// bitmaps, so they are not counted. `distinct` is how many values it
    /// has in the file.
    Uncountable {
        distinct: u64,
    },
}

/// Per value of a field, its positions in a set, per range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueCounts {
    /// The values with a position in the set, in the field's stored order.
    pub values: Vec<String>,
    /// `counts[v * ranges + r]`: the positions of the set in range `r` that
    /// hold value `v`.
    pub counts: Vec<u64>,
    /// Per range, the positions of the set that hold any value of the field
    /// (a position with several values counts once).
    pub with_field: Vec<u64>,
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

impl IndexReader<'_> {
    /// For each of `edges_ns` (nanoseconds, ascending), the number of records
    /// before it: so the positions of `[edge i, edge i + 1)` are
    /// `bounds[i]..bounds[i + 1]`. Whole-second edges are answered from the
    /// per-second count table without reading the timestamps.
    pub fn positions_before(&self, edges_ns: &[i64]) -> Result<Vec<u32>, crate::Error> {
        self.lower_bounds(None, edges_ns)
    }

    /// Whether the file's `MVAL` says no record holds two values of the low-
    /// or mid-card `field`; `false` for a file without `MVAL`, which says
    /// nothing either way.
    fn single_valued(&self, field: &str) -> Result<bool, crate::Error> {
        let Some(multi_valued) = self.sfst.multi_valued()? else {
            return Ok(false);
        };
        let Some(position) = self.field_table().iter().position(|f| f.name == field) else {
            return Ok(false);
        };
        Ok(multi_valued.binary_search(&(position as u32)).is_err())
    }

    /// The values of `field` counted under `scope`, per range of `ranges`
    /// (sorted, disjoint position ranges). A position with several values
    /// counts under each. An absent field has no values; a field of high
    /// class is [`FieldCounts::Uncountable`].
    ///
    /// The positions holding any value are the sum of the values' counts
    /// when the file's `MVAL` says no record holds two values of the field,
    /// and a count of the union of their bitmaps otherwise.
    pub fn count_values(
        &self,
        field: &str,
        scope: &PositionSet,
        ranges: &[(u32, u32)],
    ) -> Result<FieldCounts, crate::Error> {
        let total = self.summary().record_count;
        let n = ranges.len();
        let Some(location) = self.locate_field(field) else {
            return Ok(FieldCounts::Counted(ValueCounts {
                values: Vec::new(),
                counts: Vec::new(),
                with_field: vec![0; n],
            }));
        };
        let prefix = format!("{field}=");
        let prefix_len = prefix.len();
        let scope = &scope.0;

        let single_valued = match location {
            FieldLocation::Low | FieldLocation::Mid(_) => self.single_valued(field)?,
            FieldLocation::High(_) => false,
        };

        let mut names = Vec::new();
        let (counts, with_field) = match location {
            FieldLocation::Low => {
                let mut bitmaps = Vec::new();
                self.primary
                    .prefix_for_each(prefix.as_bytes(), |kv_bytes, bv| {
                        names.push(String::from_utf8_lossy(&kv_bytes[prefix_len..]).into_owned());
                        bitmaps.push((bv.desc, bv.data));
                    })?;
                count_under(total, scope, &bitmaps, ranges, single_valued)?
            }
            FieldLocation::Mid(idx) => {
                let chunk = self.sfst.mid_field(idx)?;
                let mut bitmaps = Vec::new();
                chunk.for_each(|kv_bytes, bv| {
                    names.push(String::from_utf8_lossy(&kv_bytes[prefix_len..]).into_owned());
                    let bv = BitmapRef::from(bv);
                    bitmaps.push((bv.desc, bv.data));
                });
                count_under(total, scope, &bitmaps, ranges, single_valued)?
            }
            FieldLocation::High(_) => {
                let distinct = self
                    .field_table()
                    .get(field)
                    .filter(|f| f.tier == FieldTier::High)
                    .map_or(0, |f| u64::from(f.cardinality));
                return Ok(FieldCounts::Uncountable { distinct });
            }
        };
        // Values without a position in the set are left out.
        let mut values = Vec::new();
        let mut kept = Vec::new();
        for (v, name) in names.into_iter().enumerate() {
            let row = &counts[v * n..(v + 1) * n];
            if row.iter().any(|&c| c > 0) {
                values.push(name);
                kept.extend_from_slice(row);
            }
        }
        Ok(FieldCounts::Counted(ValueCounts {
            values,
            counts: kept,
            with_field,
        }))
    }
}

/// Per value of `bitmaps` its positions in `scope` per range (value-major),
/// and per range the positions of `scope` holding any of them.
///
/// When no position holds two of the values (`single_valued`), those
/// positions are the sum of the values' counts; a sum above the positions of
/// `scope` in a range is a file whose `MVAL` leaves out a field that a record
/// holds twice, refused as corrupt. Otherwise, when `scope`
/// holds every position of the ranges (nothing but the window constrains
/// it), each value is counted from its own bitmap and the positions holding
/// any value from a count of their union, which is not built; else the
/// union is built and counted under `scope`.
fn count_under(
    total: u32,
    scope: &PosSet,
    bitmaps: &[(treight::Bitmap, &[u8])],
    ranges: &[(u32, u32)],
    single_valued: bool,
) -> Result<(Vec<u64>, Vec<u64>), crate::Error> {
    let full = PosSet::full(total);
    let own = full
        .bitmap
        .and_range_counts(&full.data, &[(scope.bitmap, &scope.data)], ranges);
    let mut covers = true;
    for (&count, &(start, end)) in own.iter().zip(ranges) {
        covers &= count == u64::from(end.min(total).saturating_sub(start));
    }
    if covers {
        let counts = full.bitmap.and_range_counts(&full.data, bitmaps, ranges);
        if single_valued {
            let with_field = summed_within(&counts, &own)?;
            return Ok((counts, with_field));
        }
        // Only the values with a position in the ranges make the union; with
        // one such value it is that value.
        let n = ranges.len();
        let mut present = Vec::new();
        let mut only = None;
        for (v, &bitmap) in bitmaps.iter().enumerate() {
            if counts[v * n..(v + 1) * n].iter().any(|&c| c > 0) {
                present.push(bitmap);
                only = Some(v);
            }
        }
        let with_field = match (present.len(), only) {
            (0, _) => vec![0; n],
            (1, Some(v)) => counts[v * n..(v + 1) * n].to_vec(),
            _ => treight::Bitmap::union_range_counts(&present, ranges),
        };
        return Ok((counts, with_field));
    }
    let counts = scope.bitmap.and_range_counts(&scope.data, bitmaps, ranges);
    if single_valued {
        let with_field = summed_within(&counts, &own)?;
        return Ok((counts, with_field));
    }
    let mut data = Vec::new();
    let presence = treight::Bitmap::union_many(total, bitmaps, &mut data);
    let with_field = scope
        .bitmap
        .and_range_counts(&scope.data, &[(presence, &data)], ranges);
    Ok((counts, with_field))
}

/// Per range, the sum over values of `counts` (value-major, a range per
/// entry of `scope`): the positions holding a value when none holds two,
/// which cannot pass the positions of the range, `scope`.
fn summed_within(counts: &[u64], scope: &[u64]) -> Result<Vec<u64>, crate::Error> {
    let sums = sum_per_range(counts, scope.len());
    for (r, (&sum, &positions)) in sums.iter().zip(scope).enumerate() {
        if sum > positions {
            return Err(crate::Error::CorruptIndex(format!(
                "MVAL: a field it leaves out holds {sum} values in {positions} records \
                 (range {r})"
            )));
        }
    }
    Ok(sums)
}

/// Per range, the sum over values of `counts` (value-major, `n` ranges).
fn sum_per_range(counts: &[u64], n: usize) -> Vec<u64> {
    let mut sums = vec![0; n];
    if n == 0 {
        return sums;
    }
    for row in counts.chunks_exact(n) {
        for (sum, &count) in sums.iter_mut().zip(row) {
            *sum += count;
        }
    }
    sums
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
