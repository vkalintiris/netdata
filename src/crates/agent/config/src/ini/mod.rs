// SPDX-License-Identifier: GPL-3.0-or-later
//! The store of one ini file: ordered sections of ordered options, each with what the generated file says of it.

mod parse;
mod render;
mod stream;
mod values;

use std::sync::{Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;

pub use values::{OnDemand, parse_boolean};

#[derive(Debug, Default)]
struct Entry {
    value: String,
    /// The default and datatype of the first read.
    read_as: Option<(String, &'static str)>,
    /// The file gave the value.
    loaded: bool,
    /// The daemon asked for the option.
    used: bool,
    /// The daemon wrote another value.
    changed: bool,
    /// `[section].name` before the first move.
    moved_from: Option<String>,
    /// The value of the file, when a read respelled it.
    reformatted_from: Option<String>,
}

impl Entry {
    fn new(value: &str) -> Self {
        Self {
            value: value.to_string(),
            ..Self::default()
        }
    }

    fn write(&mut self, value: &str) {
        self.used = true;
        if self.value != value {
            self.changed = true;
            self.value = value.to_string();
        }
    }
}

type Section = IndexMap<String, Entry>;

#[derive(Debug, Default)]
struct Inner {
    sections: IndexMap<String, Section>,
    /// `(connector, instance)` section names of exporting.conf.
    connectors: Vec<(String, String)>,
}

impl Inner {
    /// The option, created with `value` when it is missing.
    fn entry(&mut self, section: &str, name: &str, value: &str) -> &mut Entry {
        self.sections
            .entry(section.to_string())
            .or_default()
            .entry(name.to_string())
            .or_insert_with(|| Entry::new(value))
    }

    fn move_option(&mut self, from: (&str, &str), to: (&str, &str)) -> bool {
        if self
            .sections
            .get(to.0)
            .is_some_and(|s| s.contains_key(to.1))
        {
            return false;
        }
        let Some(mut entry) = self
            .sections
            .get_mut(from.0)
            .and_then(|s| s.shift_remove(from.1))
        else {
            return false;
        };
        entry
            .moved_from
            .get_or_insert_with(|| format!("[{}].{}", from.0, from.1));
        self.sections
            .entry(to.0.to_string())
            .or_default()
            .insert(to.1.to_string(), entry);
        true
    }
}

/// One ini file in memory. Every method is atomic, so it can be shared between threads as `Arc<Config>`.
///
/// A read with a default creates the option when it is missing. Names are case sensitive.
#[derive(Debug, Default)]
pub struct Config {
    inner: Mutex<Inner>,
}

impl Config {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // every change is complete when it is made, so the data of a panicked thread is still sound
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The core of every read with a default. `respell` gives the official spelling of a value of the file.
    fn read(
        &self,
        section: &str,
        name: &str,
        default: &str,
        datatype: &'static str,
        respell: impl Fn(&str) -> Option<String>,
    ) -> String {
        let mut inner = self.lock();
        let entry = inner.entry(section, name, default);
        entry.used = true;
        if entry.loaded
            && let Some(official) = respell(&entry.value)
            && official != entry.value
        {
            let written = std::mem::replace(&mut entry.value, official);
            entry.reformatted_from.get_or_insert(written);
        }
        entry
            .read_as
            .get_or_insert_with(|| (default.to_string(), datatype));
        entry.value.clone()
    }

    fn write(&self, section: &str, name: &str, value: &str) {
        self.lock().entry(section, name, value).write(value);
    }

    /// The value, or `default` when the option is missing.
    pub fn get(&self, section: &str, name: &str, default: &str) -> String {
        self.read(section, name, default, "text", |_| None)
    }

    /// A read without a default: a missing option stays missing.
    pub fn lookup(&self, section: &str, name: &str) -> Option<String> {
        let mut inner = self.lock();
        let entry = inner.sections.get_mut(section)?.get_mut(name)?;
        entry.used = true;
        Some(entry.value.clone())
    }

    pub fn set(&self, section: &str, name: &str, value: &str) {
        self.write(section, name, value);
    }

    /// Changes the value, unless the file gave it.
    pub fn set_default(&self, section: &str, name: &str, value: &str) {
        let mut inner = self.lock();
        let entry = inner.entry(section, name, value);
        if entry.loaded {
            entry.used = true;
        } else {
            entry.write(value);
        }
    }

    pub fn exists(&self, section: &str, name: &str) -> bool {
        self.lock()
            .sections
            .get(section)
            .is_some_and(|s| s.contains_key(name))
    }

    pub fn has_section(&self, section: &str) -> bool {
        self.lock().sections.contains_key(section)
    }

    /// The sections in the order they appeared.
    pub fn section_names(&self) -> Vec<String> {
        self.lock().sections.keys().cloned().collect()
    }

    /// Every option of a section, in order, all counted as read (`[host labels]` and the like).
    pub fn read_section(&self, section: &str) -> Vec<(String, String)> {
        self.lock()
            .sections
            .get_mut(section)
            .into_iter()
            .flatten()
            .map(|(name, entry)| {
                entry.used = true;
                (name.clone(), entry.value.clone())
            })
            .collect()
    }

    /// Renames or moves an option, if it exists and the target does not.
    pub fn move_option(&self, from: (&str, &str), to: (&str, &str)) -> bool {
        self.lock().move_option(from, to)
    }

    /// Renames an option in every section that has it.
    pub fn move_everywhere(&self, from: &str, to: &str) -> bool {
        let mut inner = self.lock();
        let names: Vec<String> = inner.sections.keys().cloned().collect();
        let mut moved = false;
        for section in names {
            moved |= inner.move_option((&section, from), (&section, to));
        }
        moved
    }

    /// The connector instances of a loaded exporting.conf as `(connector, instance)` section names, in the order
    /// of the file.
    pub fn connector_instances(&self) -> Vec<(String, String)> {
        self.lock().connectors.clone()
    }
}
