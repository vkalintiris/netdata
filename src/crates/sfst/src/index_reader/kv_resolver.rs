//! KvId → `key=value` resolution by position lookup — the string seam of
//! the trace session, logs rows ([`IndexReader::materialize_rows`]) and
//! the rollup ref resolver.
//!
//! KvIds are assigned per field in field-table order (tier by tier, fields
//! name-sorted, values in dictionary order), so a running cardinality sum
//! locates an id's field and its offset within the field. Every dictionary
//! FST maps a key to its sorted position (`PrefixMap::build`), so the key
//! at a position is a reverse lookup in O(key length) instead of a walk:
//!
//! - low tier: the primary FST holds every low-card field. A field's keys
//!   are contiguous there (they share the `field=` prefix), but the fields
//!   are NOT in field-table order — one name dot-extending another sorts
//!   `a.b=` before `a=` ('.' < '=') — so each field's base position is
//!   looked up, never summed;
//! - mid tier: the field's own FST, decoded without its position bitmaps;
//! - high tier: the field's sorted columnar chunk, by index.
//!
//! One resolver per file, owned by its caller. Through
//! [`key_into`](KvResolver::key_into) each chunk decodes on first use and
//! stays until the resolver is dropped, so a caller with a bounded loaded
//! layer (the trace session) frees it with that layer;
//! [`strings`](KvResolver::strings) (a logs page's ids) frees each field's
//! chunk before the next one decodes, and reads a framed high-card
//! dictionary (one with a block index) by decoding only the keys of the
//! blocks its ids fall in. An id no
//! dictionary covers (past the file's ids, or a corrupt cardinality) is
//! unresolved, never an error; a chunk that fails to decode is an error
//! and is not cached.

use std::collections::HashMap;

use crate::high_index::{BlockDecoder, DictBlock, FramedDict};
use crate::index_reader::{IndexReader, field_table_tiered};
use crate::schema::{FieldTier, HighField};

/// One field's dictionary, decoded on first use.
enum Dict {
    Unloaded,
    /// Low tier: the primary-FST position of the field's first key; `None`
    /// when the file holds no `field=` key (corrupt).
    Low(Option<u64>),
    Mid(fst::Map<Vec<u8>>),
    High(HighField),
}

/// A field of the file's table: tier, tier-relative chunk index, and its
/// dictionary.
struct Field {
    tier: FieldTier,
    chunk: u16,
    dict: Dict,
}

/// See the module docs. Always used with the same file's reader.
#[derive(Default)]
pub(crate) struct KvResolver {
    /// Parallel to the file's field table; empty until first use.
    fields: Vec<Field>,
    /// The first KvId of each field, then the file's id total.
    starts: Vec<u32>,
    /// Chunk decodes (mid and high), for tests that pin the cost.
    #[cfg(test)]
    pub(crate) loads: usize,
    /// Chunk decodes that failed, for the same tests.
    #[cfg(test)]
    pub(crate) failed_loads: usize,
    /// Mid/high chunks held now, and the most held at once, for the same
    /// tests.
    #[cfg(test)]
    resident: usize,
    #[cfg(test)]
    pub(crate) peak_resident: usize,
    /// Dictionary blocks decoded by `strings`, for the same tests.
    #[cfg(test)]
    pub(crate) block_loads: usize,
    /// Blocks held now, and the most held at once, for the same tests.
    #[cfg(test)]
    resident_blocks: usize,
    #[cfg(test)]
    pub(crate) peak_resident_blocks: usize,
}

/// How `strings` reads one framed high-card dictionary: the blocks its ids
/// fall in, each decoded when first needed and freed after its last id.
struct BlockPlan<'a> {
    dict: FramedDict<'a>,
    decoder: BlockDecoder,
    /// Ids still to resolve, per block.
    remaining: HashMap<usize, usize>,
    /// The decoded blocks of the field being resolved.
    blocks: HashMap<usize, DictBlock>,
}

impl KvResolver {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Whether anything is decoded (a trace session's loaded layer).
    pub(crate) fn is_loaded(&self) -> bool {
        !self.starts.is_empty()
    }

    /// Write `id`'s `key=value` bytes into `key` (cleared first).
    /// `Ok(false)`, with `key` empty, when no dictionary covers `id`.
    pub(crate) fn key_into(
        &mut self,
        reader: &IndexReader<'_>,
        id: u32,
        key: &mut Vec<u8>,
    ) -> Result<bool, crate::Error> {
        key.clear();
        let found = self.lookup(reader, id, key)?;
        if !found {
            // The low-tier guard rejects a key it has already written.
            key.clear();
        }
        Ok(found)
    }

    fn lookup(
        &mut self,
        reader: &IndexReader<'_>,
        id: u32,
        key: &mut Vec<u8>,
    ) -> Result<bool, crate::Error> {
        let Some(i) = self.field_of(reader, id) else {
            return Ok(false);
        };
        let offset = id - self.starts[i];
        let field = &mut self.fields[i];
        match field.tier {
            FieldTier::Low => {
                let name = reader.field_table()[i].name.as_bytes();
                let base = match &field.dict {
                    Dict::Low(base) => *base,
                    _ => {
                        let mut prefix = Vec::with_capacity(name.len() + 1);
                        prefix.extend_from_slice(name);
                        prefix.push(b'=');
                        let base = reader.primary.first_index_with_prefix(&prefix);
                        field.dict = Dict::Low(base);
                        base
                    }
                };
                // A corrupt cardinality may point past the field's keys,
                // into the next field's: only a `field=` key is this id's.
                Ok(
                    base.is_some_and(|base| reader.primary.key_at(base + u64::from(offset), key))
                        && key.len() > name.len()
                        && key.starts_with(name)
                        && key[name.len()] == b'=',
                )
            }
            FieldTier::Mid => {
                if matches!(field.dict, Dict::Unloaded) {
                    let decoded = reader.sfst.mid_field_fst(field.chunk);
                    #[cfg(test)]
                    {
                        if decoded.is_ok() {
                            self.loads += 1;
                            self.resident += 1;
                            self.peak_resident = self.peak_resident.max(self.resident);
                        } else {
                            self.failed_loads += 1;
                        }
                    }
                    field.dict = Dict::Mid(decoded?);
                }
                let Dict::Mid(map) = &field.dict else {
                    unreachable!("loaded above");
                };
                Ok(crate::prefix_map::key_at(map, u64::from(offset), key))
            }
            FieldTier::High => {
                if matches!(field.dict, Dict::Unloaded) {
                    let decoded = reader.sfst.high_field(field.chunk);
                    #[cfg(test)]
                    {
                        if decoded.is_ok() {
                            self.loads += 1;
                            self.resident += 1;
                            self.peak_resident = self.peak_resident.max(self.resident);
                        } else {
                            self.failed_loads += 1;
                        }
                    }
                    field.dict = Dict::High(decoded?);
                }
                let Dict::High(chunk) = &field.dict else {
                    unreachable!("loaded above");
                };
                let offset = offset as usize;
                if offset < chunk.len() {
                    key.extend_from_slice(chunk.key(offset));
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
    }

    /// `ids` resolved to strings (lossy UTF-8); unresolved ids are left out.
    ///
    /// A field's chunk is freed before the next field's decodes. Sorted ids
    /// (a logs page) visit each field once, so the call holds one chunk at
    /// a time instead of every chunk the page touches: on wide high-card
    /// rows that is dozens of multi-MB chunks, which double a page's peak
    /// memory and are returned to the OS and refaulted on every page.
    /// Unsorted ids resolve the same, re-decoding a revisited field.
    ///
    /// A chunk that cannot be read ends the resolving only after the others
    /// were asked for: see [`IndexReader::materialize_rows`].
    pub(crate) fn strings(
        &mut self,
        reader: &IndexReader<'_>,
        ids: &[u32],
    ) -> Result<HashMap<u32, String>, crate::Error> {
        let mut plans = self.block_plans(reader, ids)?;
        let mut out = HashMap::with_capacity(ids.len());
        let mut key = Vec::new();
        let mut current = None;
        let mut failed = None;
        // The field, and the block of its dictionary, that failed last: its
        // next ids would only fail again.
        let mut unreadable = None;
        for &id in ids {
            let field = self.field_of(reader, id);
            if let Some(i) = field
                && let Some(prev) = current.replace(i)
                && prev != i
            {
                self.unload(prev);
                if let Some(plan) = plans.get_mut(&prev) {
                    self.free_blocks(plan.blocks.len());
                    plan.blocks.clear();
                }
            }
            let mut plan = field.and_then(|i| Some((plans.get_mut(&i)?, id - self.starts[i])));
            let block = plan
                .as_ref()
                .and_then(|(plan, offset)| plan.dict.block_of(*offset));
            if unreadable == Some((field, block)) {
                continue;
            }
            let resolved = match &mut plan {
                Some((plan, offset)) => self.resolve_in_block(plan, *offset),
                None => self
                    .key_into(reader, id, &mut key)
                    .map(|found| found.then(|| String::from_utf8_lossy(&key).into_owned())),
            };
            match resolved {
                Ok(Some(value)) => {
                    out.insert(id, value);
                }
                Ok(None) => {}
                Err(e) => {
                    unreadable = Some((field, block));
                    failed = failed.or(Some(e));
                }
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// The framed high-card dictionaries `ids` fall in, each read by block
    /// however many of its blocks the ids need: measured over real files,
    /// decoding every block of a dictionary costs 0.3 to 0.9 of decoding it
    /// whole, so the block path is never the dearer one. A dictionary
    /// without a block index decodes whole.
    fn block_plans<'a>(
        &mut self,
        reader: &IndexReader<'a>,
        ids: &[u32],
    ) -> Result<HashMap<usize, BlockPlan<'a>>, crate::Error> {
        let mut offsets: HashMap<usize, Vec<u32>> = HashMap::new();
        for &id in ids {
            if let Some(i) = self.field_of(reader, id)
                && self.fields[i].tier == FieldTier::High
            {
                offsets.entry(i).or_default().push(id - self.starts[i]);
            }
        }
        let mut plans = HashMap::new();
        let mut failed = None;
        for (i, offsets) in offsets {
            let dict = match reader.sfst.high_field_dict(self.fields[i].chunk) {
                Ok(Some(dict)) => dict,
                Ok(None) => continue,
                Err(e) => {
                    failed = failed.or(Some(e));
                    continue;
                }
            };
            let mut remaining: HashMap<usize, usize> = HashMap::new();
            for offset in offsets {
                if let Some(b) = dict.block_of(offset) {
                    *remaining.entry(b).or_default() += 1;
                }
            }
            plans.insert(
                i,
                BlockPlan {
                    dict,
                    decoder: BlockDecoder::default(),
                    remaining,
                    blocks: HashMap::new(),
                },
            );
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(plans),
        }
    }

    /// The key at `offset` of `plan`'s dictionary, decoding its block if it
    /// is not held, and freeing the block after its last id. `None` past
    /// the dictionary's keys.
    fn resolve_in_block(
        &mut self,
        plan: &mut BlockPlan<'_>,
        offset: u32,
    ) -> Result<Option<String>, crate::Error> {
        let Some(b) = plan.dict.block_of(offset) else {
            return Ok(None);
        };
        let block = plan.blocks.entry(b).or_default();
        #[cfg(test)]
        if block.number().is_none() {
            self.block_loads += 1;
            self.resident_blocks += 1;
            self.peak_resident_blocks = self.peak_resident_blocks.max(self.resident_blocks);
        }
        let found = plan.dict.key_at(offset, &mut plan.decoder, block);
        let value = match found {
            Ok(Some(key)) => String::from_utf8_lossy(key).into_owned(),
            Ok(None) => unreachable!("block_of found the offset's block"),
            Err(e) => {
                plan.blocks.remove(&b);
                self.free_blocks(1);
                return Err(e);
            }
        };
        if let Some(left) = plan.remaining.get_mut(&b) {
            *left = left.saturating_sub(1);
            if *left == 0 {
                plan.blocks.remove(&b);
                self.free_blocks(1);
            }
        }
        Ok(Some(value))
    }

    /// Count `n` freed blocks (the counters exist in tests only).
    fn free_blocks(&mut self, n: usize) {
        #[cfg(test)]
        {
            self.resident_blocks -= n;
        }
        let _ = (self, n);
    }

    /// Free field `i`'s dictionary.
    fn unload(&mut self, i: usize) {
        #[cfg(test)]
        if matches!(self.fields[i].dict, Dict::Mid(_) | Dict::High(_)) {
            self.resident -= 1;
        }
        self.fields[i].dict = Dict::Unloaded;
    }

    /// The index of `id`'s field, or `None` for an id at or past the
    /// file's total.
    fn field_of(&mut self, reader: &IndexReader<'_>, id: u32) -> Option<usize> {
        if self.starts.is_empty() {
            self.init(reader);
        }
        let total = *self.starts.last().expect("init pushes the total");
        // The last field starting at or before `id`: a field of zero
        // cardinality shares its start with the next and is skipped.
        (id < total).then(|| self.starts.partition_point(|&start| start <= id) - 1)
    }

    fn init(&mut self, reader: &IndexReader<'_>) {
        let mut start = 0u32;
        for (entry, chunk) in field_table_tiered(reader.field_table()) {
            self.starts.push(start);
            self.fields.push(Field {
                tier: entry.tier,
                chunk,
                dict: Dict::Unloaded,
            });
            start = start.saturating_add(entry.cardinality);
        }
        self.starts.push(start);
    }
}

#[cfg(test)]
mod tests;
