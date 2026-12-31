// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the maps in which the programs count. Whether the kernel keeps one copy for each processor depends on the file, so the readers take both.

use std::collections::BTreeMap;

use aya::{
    Pod,
    maps::{Array, HashMap, Map, MapError, PerCpuArray, PerCpuHashMap},
};

/// Entries that are read from a map at most. When an entry is taken away while we read, the kernel begins again with the first, so on a busy
/// host reading could go on for ever.
pub const ENTRIES_MAX: usize = 1 << 20;

/// Counters made of 64-bit numbers only: the copies of all processors, added up.
pub fn array<const N: usize>(map: &Map) -> Result<Vec<[u64; N]>, MapError> {
    match map {
        Map::PerCpuArray(_) => PerCpuArray::<_, [u64; N]>::try_from(map)?
            .iter()
            .map(|copies| copies.map(|copies| sum(copies.iter())))
            .collect(),
        _ => Array::<_, [u64; N]>::try_from(map)?.iter().collect(),
    }
}

/// The copies of all processors for each key; a map with one copy for all gives one.
pub fn hash<K: Pod + Ord, V: Pod>(map: &Map) -> Result<BTreeMap<K, Vec<V>>, MapError> {
    match map {
        Map::PerCpuHashMap(_) => PerCpuHashMap::<_, K, V>::try_from(map)?
            .iter()
            .take(ENTRIES_MAX)
            .map(|entry| entry.map(|(key, copies)| (key, copies.to_vec())))
            .collect(),
        _ => HashMap::<_, K, V>::try_from(map)?
            .iter()
            .take(ENTRIES_MAX)
            .map(|entry| entry.map(|(key, value)| (key, vec![value])))
            .collect(),
    }
}

pub fn sum<'a, const N: usize>(copies: impl IntoIterator<Item = &'a [u64; N]>) -> [u64; N] {
    copies.into_iter().fold([0; N], |mut total, copy| {
        for (total, value) in total.iter_mut().zip(copy) {
            *total = total.wrapping_add(*value);
        }
        total
    })
}

/// Tells the programs of a subject whether to count for each process too, and under which id.
pub fn count_processes(
    control: &mut Map,
    enabled: bool,
    level: ProcessLevel,
) -> Result<(), MapError> {
    let settings = [u64::from(enabled), level as u64];
    match control {
        Map::PerCpuArray(_) => {
            let mut control = PerCpuArray::<_, u64>::try_from(control)?;
            let processors =
                aya::util::nr_cpus().map_err(|(_, io_error)| MapError::IoError(io_error))?;
            for (index, value) in (0..).zip(settings) {
                control.set(
                    index,
                    aya::maps::PerCpuValues::try_from(vec![value; processors])?,
                    0,
                )?;
            }
        }
        _ => {
            let mut control = Array::<_, u64>::try_from(control)?;
            for (index, value) in (0..).zip(settings) {
                control.set(index, value, 0)?;
            }
        }
    }
    Ok(())
}

/// Threads and children may be counted under an id of their own or that of a relative, which keeps the table small.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessLevel {
    RealParent = 0,
    Parent = 1,
    All = 2,
}
