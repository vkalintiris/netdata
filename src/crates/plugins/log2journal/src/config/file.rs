// SPDX-License-Identifier: GPL-3.0-or-later
//! A YAML configuration file, applied on top of what is already configured. Keys that are not known are ignored.

use super::yaml::{self, Node};
use super::{Config, RewriteSpec};
use crate::report::report;
use std::path::PathBuf;

/// Where the configurations that come with the program are. The packaging says where when it compiles.
pub const STOCK_DIR: &str = match option_env!("NETDATA_BUILD_STOCK_CONFIG_DIR") {
    Some(dir) => dir,
    None => "/usr/lib/netdata/conf.d",
};

pub fn stock_configs_dir() -> PathBuf {
    crate::system::file_path(STOCK_DIR).join("log2journal.d")
}

/// `--config NAME`
pub fn load_stock(config: &mut Config, name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("yaml configuration name cannot be empty.".to_owned());
    }
    let path = stock_configs_dir().join(format!("{name}.yaml"));
    if path.as_os_str().len() >= 4096 {
        return Err("yaml configuration filename is too long".to_owned());
    }
    load(config, &path.to_string_lossy())
}

/// `--file PATH`
pub fn load(config: &mut Config, path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("yaml configuration filename cannot be empty.".to_owned());
    }
    let failed = |e: String| format!("Error parsing YAML file {path}: {e}");
    let text = std::fs::read_to_string(crate::system::file_path(path))
        .map_err(|e| failed(e.to_string()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let document = yaml::parse(text)
        .map_err(failed)?
        .ok_or_else(|| failed("No YAML document found (empty input)".to_owned()))?;

    apply(config, &document).map_err(|e| format!("Error parsing configuration: {e}"))
}

/// C strings end at a NUL, and so does everything that is configured.
fn text(s: &str) -> &str {
    s.split('\0').next().unwrap_or_default()
}

/// A setting that may be left out. A list or a map in its place is ignored.
fn optional<'n>(node: &'n Node, path: &str, key: &str) -> Option<&'n str> {
    match node.get(key)? {
        Node::Scalar(s) => Some(text(s)),
        _ => {
            report(format_args!(
                "WARNING: '{path}.{key}' is not a single value, ignored."
            ));
            None
        }
    }
}

fn required<'n>(node: &'n Node, path: &str, key: &str) -> Result<&'n str, String> {
    match node.get(key) {
        Some(Node::Scalar(s)) => Ok(text(s)),
        Some(_) => Err(format!("cannot convert to string for '{path}.{key}'")),
        None => Err(format!("missing '{path}.{key}'")),
    }
}

fn boolean(node: &Node, path: &str, key: &str, default: bool) -> Result<bool, String> {
    let Some(value) = optional(node, path, key) else {
        return Ok(default);
    };
    let is = |words: [&str; 3]| words.iter().any(|w| value.eq_ignore_ascii_case(w));
    if is(["true", "yes", "on"]) {
        Ok(true)
    } else if is(["false", "no", "off"]) {
        Ok(false)
    } else {
        Err(format!(
            "invalid boolean string '{value}' for '{path}.{key}'"
        ))
    }
}

fn section<'n>(node: &'n Node, path: &str, key: &str) -> Result<Option<&'n Node>, String> {
    match node.get(key) {
        None => Ok(None),
        Some(map @ Node::Map(_)) => Ok(Some(map)),
        Some(_) => Err(format!("not an object '{path}.{key}'")),
    }
}

/// The maps of a list, each with its place for messages.
fn items<'n>(node: &'n Node, path: &str, key: &str) -> Result<Vec<(String, &'n Node)>, String> {
    let list = match node.get(key) {
        None => return Ok(Vec::new()),
        Some(Node::List(list)) => list,
        Some(_) => return Err(format!("not an array '{path}.{key}'")),
    };
    list.iter()
        .enumerate()
        .map(|(i, item)| {
            let place = format!("{path}.{key}[{i}]");
            match item {
                Node::Map(_) => Ok((place, item)),
                _ => Err(format!("not an object '{place}'")),
            }
        })
        .collect()
}

fn injections(config: &mut Config, node: &Node, path: &str, unmatched: bool) -> Result<(), String> {
    for (path, item) in items(node, path, "inject")? {
        let key = required(item, &path, "key")?;
        let value = required(item, &path, "value")?;
        config.add_injection(key, value, unmatched)?;
    }
    Ok(())
}

/// The sections are taken in a fixed order, not in that of the file.
fn apply(config: &mut Config, root: &Node) -> Result<(), String> {
    if let Some(pattern) = optional(root, "", "pattern") {
        config.set_pattern(pattern)?;
    }
    if let Some(prefix) = optional(root, "", "prefix") {
        config.set_prefix(prefix)?;
    }
    if let Some(filename) = section(root, "", "filename")? {
        config.set_filename_key(required(filename, ".filename", "key")?)?;
    }
    if let Some(filter) = section(root, "", "filter")? {
        if let Some(include) = optional(filter, ".filter", "include") {
            config.set_include(include)?;
        }
        if let Some(exclude) = optional(filter, ".filter", "exclude") {
            config.set_exclude(exclude)?;
        }
    }
    injections(config, root, "", false)?;
    for (path, item) in items(root, "", "rename")? {
        let new_key = required(item, &path, "new_key")?;
        let old_key = required(item, &path, "old_key")?;
        config.add_rename(new_key, old_key)?;
    }
    for (path, item) in items(root, "", "rewrite")? {
        config.add_rewrite(RewriteSpec {
            key: required(item, &path, "key")?,
            matches: optional(item, &path, "match"),
            non_empty: optional(item, &path, "not_empty"),
            value: required(item, &path, "value")?,
            inject: boolean(item, &path, "inject", false)?,
            stop: boolean(item, &path, "stop", true)?,
        })?;
    }
    if let Some(unmatched) = section(root, "", "unmatched")? {
        if let Some(key) = optional(unmatched, ".unmatched", "key") {
            config.set_unmatched_key(key);
        }
        injections(config, unmatched, ".unmatched", true)?;
    }
    Ok(())
}
