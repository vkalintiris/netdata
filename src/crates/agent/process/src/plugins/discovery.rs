// SPDX-License-Identifier: GPL-3.0-or-later
//! Which files of the plugin directories are plugins (`pluginsd_main()`).

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use nix::unistd::{AccessFlags, access};

use super::{PLUGINS, PluginConfig};

const SUFFIXES: [&str; 3] = [".plugin", "_plugin", "-plugin"];

/// Removed from the agent, but may still be on disk after an upgrade.
const OBSOLETE: [&str; 1] = ["otel-signal-viewer"];

/// The name of the plugin in a file, which names its options.
pub(super) fn plugin_name(filename: &str) -> Option<&str> {
    SUFFIXES
        .iter()
        .find_map(|suffix| filename.strip_suffix(suffix))
        .filter(|name| !name.is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Found {
    pub(crate) name: String,
    pub(crate) filename: OsString,
    pub(crate) path: PathBuf,
}

/// The plugins of one directory, enabled or not, in the order of their names.
pub(super) fn scan(directory: &Path) -> std::io::Result<Vec<Found>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let filename = entry?.file_name();
        // options of netdata.conf are text, so a name that is not cannot be configured
        let Some(name) = std::str::from_utf8(filename.as_bytes())
            .ok()
            .and_then(plugin_name)
        else {
            continue;
        };
        found.push(Found {
            name: name.to_owned(),
            path: directory.join(&filename),
            filename,
        });
    }
    found.sort_by(|a, b| a.filename.cmp(&b.filename));
    Ok(found)
}

pub(super) fn is_obsolete(name: &str) -> bool {
    OBSOLETE.contains(&name)
}

fn find_executable(directories: &[PathBuf], name: &str) -> Option<PathBuf> {
    directories.iter().find_map(|directory| {
        let found = scan(directory).ok()?;
        found
            .into_iter()
            .find(|f| {
                f.name == name && f.path.is_file() && access(&f.path, AccessFlags::X_OK).is_ok()
            })
            .map(|f| f.path)
    })
}

/// `ipmi.plugin` and `freeipmi.plugin` do the same job: one of them is chosen, once, and only that file may run
/// (`pluginsd_select_ipmi()`).
pub(super) fn select_ipmi(
    config: &dyn PluginConfig,
    directories: &[PathBuf],
    default_run: bool,
) -> Option<PathBuf> {
    let legacy_configured = config.exists(PLUGINS, "freeipmi");
    let legacy_enabled = config.boolean(PLUGINS, "freeipmi", default_run);
    let legacy_options = config.exists("plugin:freeipmi", "command options")
        && !config
            .text("plugin:freeipmi", "command options", "")
            .trim()
            .is_empty();
    // A deliberate disablement and old settings (a remote BMC, say) are kept; `ipmi = yes` overrides this.
    let default = if (legacy_configured && !legacy_enabled) || legacy_options {
        false
    } else {
        default_run
    };
    if config.boolean(PLUGINS, "ipmi", default)
        && let Some(path) = find_executable(directories, "ipmi")
    {
        return Some(path);
    }
    if legacy_enabled {
        return find_executable(directories, "freeipmi");
    }
    None
}

pub(super) fn is_ipmi(name: &str) -> bool {
    matches!(name, "ipmi" | "freeipmi")
}

#[cfg(test)]
mod tests;
