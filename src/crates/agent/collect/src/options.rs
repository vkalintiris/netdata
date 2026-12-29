// SPDX-License-Identifier: GPL-3.0-or-later
//! The options of `netdata.conf` that modules read.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use indexmap::IndexMap;

use crate::Toggle;

/// `netdata.conf`. Every read with a default registers that default, so that the generated file shows the option.
pub trait Options: Send + Sync {
    fn text(&self, section: &str, name: &str, default: &str) -> String;
    fn boolean(&self, section: &str, name: &str, default: bool) -> bool;
    fn toggle(&self, section: &str, name: &str, default: Toggle) -> Toggle;
    fn number(&self, section: &str, name: &str, default: i64) -> i64;
    /// In seconds.
    fn seconds(&self, section: &str, name: &str, default: i64) -> i64;
    fn milliseconds(&self, section: &str, name: &str, default: i64) -> i64;
    /// Whether there is a value, given by the user or registered before.
    fn exists(&self, section: &str, name: &str) -> bool;
    /// Replaces a value that cannot be used, so that the user sees the one in use.
    fn set_seconds(&self, section: &str, name: &str, value: i64);
    fn set_milliseconds(&self, section: &str, name: &str, value: i64);
    /// Moves an option that had another place, unless the new one is set.
    fn move_option(&self, from: (&str, &str), to: (&str, &str));
}

/// One section of the options.
#[derive(Clone)]
pub struct Section {
    options: Arc<dyn Options>,
    name: String,
    only_if_set: bool,
}

impl Section {
    pub fn new(options: Arc<dyn Options>, name: impl Into<String>) -> Self {
        Self {
            options,
            name: name.into(),
            only_if_set: false,
        }
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    /// The section of a device: `[plugin:proc:/proc/net/dev:eth0]`.
    pub fn device(&self, name: &str) -> Self {
        Self::new(self.options.clone(), format!("{}:{name}", self.name))
    }
    /// Reads options that the user set and registers no others. For sections of devices, of which there can be many.
    pub fn only_if_set(self) -> Self {
        Self {
            only_if_set: true,
            ..self
        }
    }

    fn read<T>(&self, name: &str, default: T, read: impl FnOnce(&dyn Options, T) -> T) -> T {
        if self.only_if_set && !self.options.exists(&self.name, name) {
            default
        } else {
            read(&*self.options, default)
        }
    }
    pub fn text(&self, name: &str, default: &str) -> String {
        self.read(name, default.to_owned(), |options, default| {
            options.text(&self.name, name, &default)
        })
    }
    pub fn path(&self, name: &str, default: &Path) -> PathBuf {
        self.text(name, &default.to_string_lossy()).into()
    }
    pub fn boolean(&self, name: &str, default: bool) -> bool {
        self.read(name, default, |options, default| {
            options.boolean(&self.name, name, default)
        })
    }
    pub fn toggle(&self, name: &str, default: Toggle) -> Toggle {
        self.read(name, default, |options, default| {
            options.toggle(&self.name, name, default)
        })
    }
    pub fn number(&self, name: &str, default: i64) -> i64 {
        self.read(name, default, |options, default| {
            options.number(&self.name, name, default)
        })
    }
    pub fn seconds(&self, name: &str, default: i64) -> i64 {
        self.read(name, default, |options, default| {
            options.seconds(&self.name, name, default)
        })
    }
    /// An interval, which is raised to `least` when the user gave less.
    pub fn interval(&self, name: &str, default: u32, least: u32) -> u32 {
        let given = self.seconds(name, default.into());
        let used = u32::try_from(given.clamp(least.into(), i32::MAX.into())).unwrap_or(least);
        if i64::from(used) != given {
            self.options.set_seconds(&self.name, name, used.into());
        }
        used
    }
    pub fn milliseconds(&self, name: &str, default: i64) -> i64 {
        self.read(name, default, |options, default| {
            options.milliseconds(&self.name, name, default)
        })
    }
    pub fn set_milliseconds(&self, name: &str, value: i64) {
        self.options.set_milliseconds(&self.name, name, value);
    }
    /// The option was in another section, or had another name.
    pub fn moved_from(&self, section: &str, old_name: &str, name: &str) {
        self.options
            .move_option((section, old_name), (&self.name, name));
    }
}

/// Options in memory, for tests. It keeps what was registered.
#[derive(Default)]
pub struct MemoryOptions(Mutex<IndexMap<(String, String), String>>);

impl MemoryOptions {
    /// From `(section, name, value)`.
    pub fn new<'a>(values: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>) -> Arc<Self> {
        let values = values
            .into_iter()
            .map(|(section, name, value)| ((section.into(), name.into()), value.into()));
        Arc::new(Self(Mutex::new(values.collect())))
    }
    fn all(&self) -> std::sync::MutexGuard<'_, IndexMap<(String, String), String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// Every `(section, name, value)`.
    pub fn entries(&self) -> Vec<(String, String, String)> {
        let all = self.all();
        let entry = |((section, name), value): (&(String, String), &String)| {
            (section.clone(), name.clone(), value.clone())
        };
        all.iter().map(entry).collect()
    }
    /// The names and values of a section, in the order they were set or read.
    pub fn section(&self, section: &str) -> Vec<(String, String)> {
        let all = self.all();
        let of_section = all.iter().filter(|((of, _), _)| of == section);
        of_section
            .map(|((_, name), value)| (name.clone(), value.clone()))
            .collect()
    }
    fn parsed<T: std::str::FromStr + ToString>(&self, section: &str, name: &str, default: T) -> T {
        let text = self.text(section, name, &default.to_string());
        text.parse().unwrap_or(default)
    }
    fn set(&self, section: &str, name: &str, value: String) {
        self.all().insert((section.into(), name.into()), value);
    }
}

impl Options for MemoryOptions {
    fn text(&self, section: &str, name: &str, default: &str) -> String {
        self.all()
            .entry((section.into(), name.into()))
            .or_insert_with(|| default.into())
            .clone()
    }
    fn boolean(&self, section: &str, name: &str, default: bool) -> bool {
        let default = if default { Toggle::Yes } else { Toggle::No };
        self.toggle(section, name, default) != Toggle::No
    }
    fn toggle(&self, section: &str, name: &str, default: Toggle) -> Toggle {
        let text = match default {
            Toggle::No => "no",
            Toggle::Yes => "yes",
            Toggle::Auto => "auto",
        };
        match self.text(section, name, text).as_str() {
            "no" => Toggle::No,
            "yes" => Toggle::Yes,
            "auto" => Toggle::Auto,
            _ => default,
        }
    }
    fn number(&self, section: &str, name: &str, default: i64) -> i64 {
        self.parsed(section, name, default)
    }
    fn seconds(&self, section: &str, name: &str, default: i64) -> i64 {
        self.parsed(section, name, default)
    }
    fn milliseconds(&self, section: &str, name: &str, default: i64) -> i64 {
        self.parsed(section, name, default)
    }
    fn exists(&self, section: &str, name: &str) -> bool {
        self.all().contains_key(&(section.into(), name.into()))
    }
    fn set_seconds(&self, section: &str, name: &str, value: i64) {
        self.set(section, name, value.to_string());
    }
    fn set_milliseconds(&self, section: &str, name: &str, value: i64) {
        self.set(section, name, value.to_string());
    }
    fn move_option(&self, from: (&str, &str), to: (&str, &str)) {
        let mut all = self.all();
        let to = (to.0.to_owned(), to.1.to_owned());
        if !all.contains_key(&to)
            && let Some(value) = all.shift_remove(&(from.0.to_owned(), from.1.to_owned()))
        {
            all.insert(to, value);
        }
    }
}
