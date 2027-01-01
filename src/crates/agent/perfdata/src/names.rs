// SPDX-License-Identifier: GPL-3.0-or-later

//! The table of numbers and names of objects and counters.

use std::{collections::HashMap, sync::Arc};

/// Names by number, and the other way round, as every module asks for the numbers of its objects at every tick. Reading the
/// table is work: do it once, and again when the registry key changes.
#[derive(Debug, Default, Clone)]
pub struct Names {
    by_number: HashMap<u32, Arc<str>>,
    /// Of equal names the lowest number.
    by_name: HashMap<Arc<str>, u32>,
}

impl Names {
    /// Reads a `REG_MULTI_SZ` in UTF-16LE, as `RegQueryValueExW` returns it: a number, its name, the next number,
    /// its name, and an empty string at the end. A pair with a bad number or an empty name is left out, and so is
    /// what follows the end or a cut.
    pub fn parse(bytes: &[u8]) -> Self {
        let units: Vec<u16> = bytes
            .as_chunks()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();

        // Only strings that have their terminator: the last piece of a split has none.
        let mut strings = units.split(|&u| u == 0).collect::<Vec<_>>();
        strings.pop();

        let mut by_number: HashMap<u32, Arc<str>> = HashMap::with_capacity(strings.len() / 2);
        for &[number, name] in strings.as_chunks().0 {
            if number.is_empty() {
                break;
            }
            let Ok(number) = String::from_utf16_lossy(number).parse::<u32>() else {
                continue;
            };
            if !name.is_empty() {
                by_number.insert(number, Arc::from(String::from_utf16_lossy(name)));
            }
        }

        let mut by_name: HashMap<Arc<str>, u32> = HashMap::with_capacity(by_number.len());
        for (&number, name) in &by_number {
            let lowest = by_name.entry(name.clone()).or_insert(number);
            *lowest = number.min(*lowest);
        }
        Self { by_number, by_name }
    }

    pub fn name(&self, number: u32) -> Option<&str> {
        self.by_number.get(&number).map(|name| &**name)
    }

    /// The number to ask the registry for. Of equal names the lowest number is the one.
    pub fn number(&self, name: &str) -> Option<u32> {
        self.by_name.get(name).copied()
    }

    /// False when the table lacks names that every Windows has in English. Objects are found by English name, so
    /// with a table in another language nothing is found, and the caller should say so.
    pub fn is_english(&self) -> bool {
        ["System", "Memory", "Process"]
            .iter()
            .all(|name| self.number(name).is_some())
    }
}
