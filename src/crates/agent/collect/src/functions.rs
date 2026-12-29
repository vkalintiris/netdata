// SPDX-License-Identifier: GPL-3.0-or-later
//! The Functions of the collectors: what the modules publish for them, and their registration.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use indexmap::IndexMap;
use nd_functions::{Access, Definition, HostFunctions, Origin, Reply, local, status};
use nd_text::{
    JsonWriter,
    fields::{
        Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
        FieldVisual, add_field,
    },
};

pub use crate::modules::{
    diskspace::{MountPoint, MountPointsTable},
    diskstats::{BlockDevice, BlockDevicesTable},
};
use crate::{ModuleDef, Setup, modules};

/// The answer of `systemd-services` when `services`, of `containers-vms` otherwise. `now` is in seconds since the epoch.
pub fn cgroups_table(setup: &Setup, services: bool, hostname: &str, now: i64) -> Vec<u8> {
    modules::cgroups::table(setup, services, hostname, now)
}

/// The rows that a module keeps up to date for its Function, in the order they came. The Function reads them from another
/// thread, so a row holds [`Reading`](crate::Reading)s and no values.
pub(crate) struct Published<R>(Mutex<IndexMap<String, Arc<R>>>);

impl<R> Default for Published<R> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<R> Published<R> {
    fn all(&self) -> MutexGuard<'_, IndexMap<String, Arc<R>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn put(&self, key: &str, row: R) {
        let row = Arc::new(row);
        let mut all = self.all();
        match all.get_mut(key) {
            Some(there) => *there = row,
            None => {
                all.insert(key.into(), row);
            }
        }
    }
    pub fn remove(&self, key: &str) {
        self.all().shift_remove(key);
    }
    pub fn clear(&self) {
        self.all().clear();
    }
    pub fn rows(&self) -> Vec<Arc<R>> {
        self.all().values().cloned().collect()
    }
}

/// A column of text. They are filtered by their values.
pub(crate) fn text_column<'a>(key: &'a str, name: &'a str, options: FieldOptions) -> Field<'a> {
    Field {
        key,
        name,
        kind: FieldType::String,
        visual: FieldVisual::Value,
        transform: FieldTransform::None,
        summary: FieldSummary::Count,
        filter: FieldFilter::Multiselect,
        options,
        ..Field::default()
    }
}

/// A column of numbers, shown as bars up to `max`.
pub(crate) fn bar_column<'a>(
    key: &'a str,
    name: &'a str,
    units: &'a str,
    max: f64,
    visible: bool,
) -> Field<'a> {
    Field {
        key,
        name,
        kind: FieldType::BarWithInteger,
        visual: FieldVisual::Bar,
        transform: FieldTransform::Number,
        decimal_points: 2,
        units: Some(units),
        max: Some(max),
        sort: FieldSort {
            descending: true,
            fixed: false,
        },
        summary: FieldSummary::Sum,
        filter: FieldFilter::None,
        options: FieldOptions {
            visible,
            ..FieldOptions::default()
        },
        ..Field::default()
    }
}

/// The `columns` member.
pub(crate) fn columns(json: &mut JsonWriter, fields: &[Field<'_>]) {
    json.member_add_object("columns");
    for (index, field) in fields.iter().enumerate() {
        add_field(json, index, field);
    }
    json.object_close();
}

fn strings(json: &mut JsonWriter, items: &[&str]) {
    for item in items {
        json.add_array_item_string(item);
    }
}

/// The `charts` and `default_charts` members: each chart by name with its columns, all stacked bars.
pub(crate) fn charts(json: &mut JsonWriter, charts: &[(&str, &[&str])], defaults: &[(&str, &str)]) {
    json.member_add_object("charts");
    for (name, of) in charts {
        json.member_add_object(name);
        json.member_add_string("name", name);
        json.member_add_string("type", "stacked-bar");
        json.member_add_array("columns");
        strings(json, of);
        json.array_close();
        json.object_close();
    }
    json.object_close();
    json.member_add_array("default_charts");
    for (chart, column) in defaults {
        json.add_array_item_array();
        strings(json, &[chart, column]);
        json.array_close();
    }
    json.array_close();
}

fn now_seconds() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| i64::try_from(now.as_secs()).unwrap_or(i64::MAX))
}

fn add(
    host: &HostFunctions,
    name: &str,
    help: &str,
    priority: i32,
    body: impl Fn(i64) -> Vec<u8> + Send + Sync + 'static,
) {
    let definition = Definition {
        name: name.as_bytes(),
        help: help.as_bytes(),
        tags: b"top",
        timeout_s: 10,
        priority,
        version: 0,
        // anonymous data
        access: Access::ANY,
    };
    let provider = local(move |_| Reply::json(status::OK, body(now_seconds())));
    host.register(Origin::Daemon, definition, provider);
}

/// Registers `block-devices`, `mount-points`, `containers-vms` and `systemd-services` for this host, each only when its
/// module is not switched off.
pub fn register(setup: &Arc<Setup>, host: &HostFunctions, hostname: &str) {
    let on = |module: &ModuleDef| {
        let options = &setup.options;
        options.boolean(module.switch_section, module.name, module.enabled)
    };
    if on(&modules::diskstats::MODULE) {
        let (setup, hostname) = (setup.clone(), hostname.to_owned());
        add(
            host,
            "block-devices",
            modules::diskstats::HELP,
            0,
            move |now| BlockDevicesTable::read(&setup).to_json(&hostname, now),
        );
    }
    if on(&modules::diskspace::MODULE) {
        let (setup, hostname) = (setup.clone(), hostname.to_owned());
        add(
            host,
            "mount-points",
            modules::diskspace::HELP,
            0,
            move |now| MountPointsTable::read(&setup).to_json(&hostname, now),
        );
    }
    if on(&modules::cgroups::MODULE) {
        // a half and a third of the default: they are listed before the others
        for (name, help, services, priority) in [
            (
                "containers-vms",
                modules::cgroups::CONTAINERS_HELP,
                false,
                50,
            ),
            (
                "systemd-services",
                modules::cgroups::SERVICES_HELP,
                true,
                33,
            ),
        ] {
            let (setup, hostname) = (setup.clone(), hostname.to_owned());
            add(host, name, help, priority, move |now| {
                cgroups_table(&setup, services, &hostname, now)
            });
        }
    }
}
