// SPDX-License-Identifier: GPL-3.0-or-later
//! The `[section]` / `name = value` files of the daemon, as `inicfg_load()` reads them: `cloud.conf`
//! and `claim.conf`.

use std::io;
use std::path::Path;

/// A file is a few lines; anything this large is not one.
pub(crate) const FILE_LIMIT: u64 = 1024 * 1024;

// no `Debug`: the files hold claiming tokens
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Ini {
    sections: Vec<(String, Vec<(String, String)>)>,
}

impl Ini {
    pub(crate) fn parse(text: &str) -> Self {
        let mut ini = Self::default();
        let mut current = None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                current = Some(name.to_string());
                continue;
            }
            let (Some(section), Some((name, value))) = (&current, line.split_once('=')) else {
                tracing::error!("CONFIG: ignoring a line outside a section or without '='");
                continue;
            };
            let name = name.trim();
            if !name.is_empty() && !name.starts_with('#') {
                ini.set(section, name, value.trim());
            }
        }
        ini
    }

    /// `Ok(None)` when there is no such file.
    pub(crate) fn load(path: &Path) -> io::Result<Option<Self>> {
        match nd_files::read_users_text(path, FILE_LIMIT) {
            Ok(text) => Ok(Some(Self::parse(&text))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(crate) fn get(&self, section: &str, name: &str) -> Option<&str> {
        let (_, options) = self.sections.iter().find(|(s, _)| s == section)?;
        let (_, value) = options.iter().find(|(n, _)| n == name)?;
        Some(value)
    }

    /// A value with a line break would become other options, so line breaks are dropped.
    pub(crate) fn set(&mut self, section: &str, name: &str, value: &str) {
        let value: String = value
            .chars()
            .filter(|c| !matches!(c, '\n' | '\r' | '\0'))
            .collect();
        let at = match self.sections.iter().position(|(s, _)| s == section) {
            Some(at) => at,
            None => {
                self.sections.push((section.to_string(), Vec::new()));
                self.sections.len() - 1
            }
        };
        let Some((_, options)) = self.sections.get_mut(at) else {
            return;
        };
        match options.iter_mut().find(|(n, _)| n == name) {
            Some((_, old)) => *old = value,
            None => options.push((name.to_string(), value)),
        }
    }

    pub(crate) fn remove(&mut self, section: &str, name: &str) -> Option<String> {
        let (_, options) = self.sections.iter_mut().find(|(s, _)| s == section)?;
        let at = options.iter().position(|(n, _)| n == name)?;
        Some(options.remove(at).1)
    }

    pub(crate) fn generate(&self) -> String {
        let mut out = String::new();
        for (section, options) in &self.sections {
            out.push_str(&format!("\n[{section}]\n"));
            for (name, value) in options {
                out.push_str(&format!("\t{name} = {value}\n"));
            }
        }
        out
    }
}
