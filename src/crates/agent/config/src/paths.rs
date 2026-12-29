// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading a user directory of `*.conf` files over a stock one.

use std::ffi::OsString;
use std::fs;
use std::path::Path;

const MAX_DEPTH: usize = 3;

fn is_conf(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "conf") && path.is_file()
}

fn entries(directory: &Path) -> Vec<OsString> {
    match fs::read_dir(directory) {
        Ok(entries) => {
            let mut names: Vec<_> = entries.filter_map(|e| Some(e.ok()?.file_name())).collect();
            names.sort();
            names
        }
        Err(error) => {
            tracing::error!(
                "CONFIG cannot open config directory '{}': {error}",
                directory.display()
            );
            Vec::new()
        }
    }
}

/// Calls `load(file, is_stock)` for every `*.conf` under `user`, then for those under `stock` that `user` does not
/// replace with a file of the same name.
pub fn walk_config_dirs(user: &Path, stock: &Path, load: &mut impl FnMut(&Path, bool)) {
    walk(user, stock, 0, load);
}

fn walk(user: &Path, stock: &Path, depth: usize, load: &mut impl FnMut(&Path, bool)) {
    if depth > MAX_DEPTH {
        tracing::error!(
            "CONFIG: Max directory depth reached while reading user path '{}', stock path '{}'",
            user.display(),
            stock.display()
        );
        return;
    }

    for name in entries(user) {
        let path = user.join(&name);
        if path.is_dir() {
            walk(&path, &stock.join(&name), depth + 1, load);
        } else if is_conf(&path) {
            load(&path, false);
        }
    }

    if user == stock {
        return;
    }
    for name in entries(stock) {
        let (path, own) = (stock.join(&name), user.join(&name));
        if path.is_dir() {
            // a subdirectory the user also has was read above, both sides
            if !own.is_dir() {
                walk(&own, &path, depth + 1, load);
            }
        } else if is_conf(&path) && !own.is_file() {
            load(&path, true);
        }
    }
}
