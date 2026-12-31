// SPDX-License-Identifier: GPL-3.0-or-later
//! The maps with one row for each process. All begin with the time of the last change, the ids of the process and its name; the counters
//! follow, most of them with 32 bits.

use std::collections::BTreeMap;

use aya::maps::{HashMap, Map, MapData, MapError, PerCpuHashMap};

use crate::counters::ENTRIES_MAX;

/// Where a counter is in a row, in words of 32 bits.
#[derive(Clone, Copy, Debug)]
pub enum Field {
    Word(usize),
    /// Two words; the first is the lower half.
    Long(usize),
}

/// Rows of `WORDS` words with `N` counters.
#[derive(Clone, Copy, Debug)]
pub struct Layout<const WORDS: usize, const N: usize> {
    /// The first of the four words with the name.
    pub name: usize,
    pub counters: [Field; N],
}

/// What was counted for one process, as in the kernel: numbers of 32 bits begin again at zero after their end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row<const N: usize> {
    pub name: [u8; 16],
    pub counts: [u64; N],
}

pub type Rows<const N: usize> = BTreeMap<u32, Row<N>>;

impl<const WORDS: usize, const N: usize> Layout<WORDS, N> {
    /// The copies of all processors in one. A processor on which the process never ran has a row of zeros.
    pub fn read(&self, copies: &[[u32; WORDS]]) -> Row<N> {
        let mut row = Row {
            name: [0; 16],
            counts: [0; N],
        };
        for copy in copies {
            let word = |at: usize| copy.get(at).copied().unwrap_or(0);
            if row.name[0] == 0 {
                for (at, bytes) in (self.name..).zip(row.name.as_chunks_mut::<4>().0) {
                    *bytes = word(at).to_ne_bytes();
                }
            }
            for (count, field) in row.counts.iter_mut().zip(self.counters) {
                *count = match field {
                    Field::Word(at) => u64::from((*count as u32).wrapping_add(word(at))),
                    Field::Long(at) => {
                        count.wrapping_add(u64::from(word(at)) | u64::from(word(at + 1)) << 32)
                    }
                };
            }
        }
        row
    }

    /// How much was counted between two readings of a process. A counter that went back belongs to a new row, for a new process with the
    /// same id, and all of it is new; one that passed the end of its 32 bits only looks like that.
    pub fn growth(&self, before: &[u64; N], now: &[u64; N]) -> [u64; N] {
        let mut growth = [0; N];
        for (((growth, before), now), field) in
            growth.iter_mut().zip(before).zip(now).zip(self.counters)
        {
            let difference = now.wrapping_sub(*before);
            *growth = match field {
                Field::Word(_) if (difference as u32).cast_signed() >= 0 => {
                    u64::from(difference as u32)
                }
                Field::Long(_) if difference.cast_signed() >= 0 => difference,
                _ => *now,
            };
        }
        growth
    }

    /// Reads all rows.
    pub fn read_all(&self, map: &Map) -> Result<Rows<N>, MapError> {
        match map {
            Map::PerCpuHashMap(_) => PerCpuHashMap::<_, u32, [u32; WORDS]>::try_from(map)?
                .iter()
                .take(ENTRIES_MAX)
                .map(|row| row.map(|(process, copies)| (process, self.read(&copies))))
                .collect(),
            _ => HashMap::<_, u32, [u32; WORDS]>::try_from(map)?
                .iter()
                .take(ENTRIES_MAX)
                .map(|row| row.map(|(process, copy)| (process, self.read(&[copy]))))
                .collect(),
        }
    }

    /// Takes rows out of the map, which has room for only so many.
    pub fn remove(&self, map: &mut Map, processes: &[u32]) -> Result<(), MapError> {
        let mut rows = RowsMut::<WORDS>::of(map)?;
        for process in processes {
            match rows.remove(*process) {
                Ok(()) | Err(MapError::KeyNotFound) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

enum RowsMut<'a, const WORDS: usize> {
    PerProcessor(PerCpuHashMap<&'a mut MapData, u32, [u32; WORDS]>),
    One(HashMap<&'a mut MapData, u32, [u32; WORDS]>),
}

impl<'a, const WORDS: usize> RowsMut<'a, WORDS> {
    fn of(map: &'a mut Map) -> Result<Self, MapError> {
        Ok(match map {
            Map::PerCpuHashMap(_) => Self::PerProcessor(map.try_into()?),
            _ => Self::One(map.try_into()?),
        })
    }

    fn remove(&mut self, process: u32) -> Result<(), MapError> {
        match self {
            Self::PerProcessor(rows) => rows.remove(&process),
            Self::One(rows) => rows.remove(&process),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: Layout<8, 2> = Layout {
        name: 0,
        counters: [Field::Word(4), Field::Long(6)],
    };

    fn copy(name: &[u8; 4], word: u32, long: u64) -> [u32; 8] {
        let mut copy = [0; 8];
        copy[0] = u32::from_ne_bytes(*name);
        copy[4] = word;
        copy[6] = long as u32;
        copy[7] = (long >> 32) as u32;
        copy
    }

    #[test]
    fn processors_are_added_up() {
        let row = LAYOUT.read(&[
            [0; 8],
            copy(b"bash", 3, 1 << 33),
            copy(b"bash", u32::MAX, 5),
        ]);
        assert_eq!(&row.name[..5], b"bash\0");
        assert_eq!(row.counts, [2, (1 << 33) + 5]);
    }

    #[test]
    fn short_counters_go_on_after_their_end() {
        let growth = LAYOUT.growth(&[u64::from(u32::MAX), 10], &[4, 12]);
        assert_eq!(growth, [5, 2]);
    }

    #[test]
    fn a_new_process_with_the_same_id_begins_at_zero() {
        assert_eq!(LAYOUT.growth(&[1000, 5000], &[3, 40]), [3, 40]);
    }
}
