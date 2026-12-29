// SPDX-License-Identifier: GPL-3.0-or-later
//! The walk over the directories of one hierarchy.

use std::{collections::HashSet, fs, io, path::Path};

use nd_text::pattern::SimplePattern;

use super::record::directory;

/// Paths whose errors were logged, so that each is logged once. It is bounded, for trees that come and go.
#[derive(Default)]
pub(super) struct OpenErrors(HashSet<String>);

const OPEN_ERRORS_MAX: usize = 256;

impl OpenErrors {
    fn log(&mut self, path: &Path, error: &io::Error, below_base: bool) {
        if self.0.len() >= OPEN_ERRORS_MAX {
            self.0.clear();
        }
        if !self.0.insert(path.to_string_lossy().into_owned()) {
            return;
        }
        if below_base && error.kind() == io::ErrorKind::PermissionDenied {
            tracing::debug!("cannot open directory '{}': {error}", path.display());
        } else {
            tracing::error!("cannot open directory '{}': {error}", path.display());
        }
    }
}

/// Calls `found` with the id of the base and of each directory below it, parents first. The children of a directory are
/// visited when `search` matches its id. False when the base cannot be opened.
pub(super) fn walk(
    base: &Path,
    search: &SimplePattern,
    errors: &mut OpenErrors,
    mut found: impl FnMut(&str),
) -> bool {
    // a stack and not recursion: the directories that wait, the next one last
    let mut waiting = vec![String::new()];
    while let Some(relative) = waiting.pop() {
        let path = directory(base, &relative);
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(error) => {
                errors.log(&path, &error, !relative.is_empty());
                if relative.is_empty() {
                    return false;
                }
                continue;
            }
        };
        let id = if relative.is_empty() { "/" } else { &relative };
        found(id);
        if !search.matches(id) {
            continue;
        }
        let first_child = waiting.len();
        for entry in entries.map_while(Result::ok) {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            match entry.file_name().to_str() {
                Some(name) => waiting.push(format!("{relative}/{name}")),
                None => tracing::debug!("a directory of '{}' is not text", path.display()),
            }
        }
        if let Some(children) = waiting.get_mut(first_child..) {
            children.reverse();
        }
    }
    true
}
