// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading a file: `[section]` and `name = value` lines; no quoting, no escaping, no inline comments.

use std::io;
use std::path::Path;
use std::time::Duration;

use super::{Config, Inner};

/// A generated netdata.conf has less than a thousandth of it.
const LARGEST_FILE: u64 = 64 * 1024 * 1024;

/// How long the writer of a pipe may be silent.
const PATIENCE: Duration = Duration::from_secs(60);

const EXPORTING_GLOBAL: [&str; 2] = ["exporting:global", "prometheus:exporter"];

/// The exporting connectors, each of which may also name its protocol.
const CONNECTORS: [(&str, &[&str]); 5] = [
    ("graphite", &["plaintext", "http", "https"]),
    ("json", &["plaintext", "http", "https"]),
    ("opentsdb", &["telnet", "http", "https"]),
    ("prometheus_remote_write", &["http", "https"]),
    ("mongodb", &["plaintext"]),
];

fn is_connector(name: &str) -> bool {
    let (kind, protocol) = name
        .split_once(':')
        .map_or((name, None), |(k, p)| (k, Some(p)));
    CONNECTORS
        .iter()
        .any(|(k, protocols)| *k == kind && protocol.is_none_or(|p| protocols.contains(&p)))
}

/// The text of a file without the byte order mark that editors of Windows write, which would hide the first line. None
/// for UTF-16, as PowerShell 5 writes it with `>`.
fn utf8(data: &[u8]) -> Option<&[u8]> {
    match data {
        [0xff, 0xfe, ..] | [0xfe, 0xff, ..] => None,
        [0xef, 0xbb, 0xbf, text @ ..] => Some(text),
        text => Some(text),
    }
}

/// The state of one file being read.
struct Parser<'a> {
    inner: &'a mut Inner,
    exporting: bool,
    overwrite_used: bool,
    only_section: Option<&'a str>,
    section: Option<String>,
    /// The connector type of the current instance section of exporting.conf.
    connector: Option<String>,
    unnamed_instances: usize,
}

impl Parser<'_> {
    fn header(&mut self, name: &str) {
        let mut name = name.to_string();
        self.section = None;
        self.connector = None;
        if self.exporting && !EXPORTING_GLOBAL.contains(&name.as_str()) {
            // `[type:instance]`; a bare connector type is reserved for the section that collects its instances
            let Some((connector, instance)) = name
                .rsplit_once(':')
                .filter(|(connector, _)| !is_connector(&name) && is_connector(connector))
            else {
                tracing::error!("Section ({name}) does not specify a valid connector");
                return;
            };
            self.connector = Some(connector.to_string());
            name = if instance.is_empty() {
                self.unnamed_instances += 1;
                format!("instance_{}", self.unnamed_instances)
            } else {
                instance.to_string()
            };
            if self.inner.sections.contains_key(&name) {
                tracing::error!("Instance ({name}) already exists");
                return;
            }
        }
        if self.only_section.is_none_or(|only| only == name) {
            self.inner.sections.entry(name.clone()).or_default();
            if let Some(connector) = &self.connector {
                self.inner.sections.entry(connector.clone()).or_default();
                self.inner
                    .connectors
                    .push((connector.clone(), name.clone()));
            }
        }
        self.section = Some(name);
    }

    fn line(&mut self, file: &Path, number: usize, line: &str) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            return self.header(name);
        }
        let file = file.display();
        let Some(section) = &self.section else {
            // the line is not logged: options of a rejected exporting section land here, credentials included
            tracing::error!(
                "CONFIG: ignoring line {number} of file '{file}', it is outside all sections."
            );
            return;
        };
        if self.only_section.is_some_and(|only| only != section) {
            return;
        }
        let Some((name, value)) = line.split_once('=') else {
            tracing::error!(
                "CONFIG: ignoring line {number} ('{line}') of file '{file}', there is no = in it."
            );
            return;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() {
            tracing::error!("CONFIG: ignoring line {number} of file '{file}', name is empty.");
            return;
        }
        let entry = self.inner.entry(section, name, value);
        if !entry.used || self.overwrite_used {
            entry.value = value.to_string();
        }
        entry.loaded = true;
    }
}

impl Config {
    /// Adds the contents of `file`. A later line wins over an earlier one, unless the daemon already read the option
    /// and `overwrite_used` is false. Returns false when the file cannot be read.
    pub fn load(&self, file: &Path, overwrite_used: bool) -> bool {
        self.add(
            file,
            nd_files::read(file, LARGEST_FILE),
            overwrite_used,
            None,
        )
    }

    /// [`Config::load`] for the file that the command line names, which may also be a pipe.
    pub(crate) fn load_named(&self, file: &Path, overwrite_used: bool) -> bool {
        let read = nd_files::read_named(file, LARGEST_FILE, PATIENCE);
        self.add(file, read, overwrite_used, None)
    }

    /// Reads one section again, forgetting its old options first, so that the ones removed from the file do not
    /// survive.
    pub fn reload_section(&self, file: &Path, section: &str) -> bool {
        self.add(
            file,
            nd_files::read(file, LARGEST_FILE),
            true,
            Some(section),
        )
    }

    fn add(
        &self,
        file: &Path,
        read: io::Result<Vec<u8>>,
        overwrite_used: bool,
        only_section: Option<&str>,
    ) -> bool {
        let data = match read {
            Ok(data) => data,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::info!(
                        "CONFIG: cannot read file '{}': {error}. Using internal defaults.",
                        file.display()
                    );
                }
                return false;
            }
        };

        let Some(data) = utf8(&data) else {
            tracing::error!(
                "CONFIG: file '{}' is UTF-16, which is not read. Save it as UTF-8.",
                file.display()
            );
            return false;
        };

        let mut inner = self.lock();
        if let Some(options) = only_section.and_then(|name| inner.sections.get_mut(name)) {
            options.clear();
        }
        let mut parser = Parser {
            inner: &mut inner,
            exporting: file.to_string_lossy().contains("exporting.conf"),
            overwrite_used,
            only_section,
            section: None,
            connector: None,
            unnamed_instances: 0,
        };
        for (index, line) in String::from_utf8_lossy(data).lines().enumerate() {
            parser.line(file, index + 1, line);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(config: &Config, data: &[u8], only_section: Option<&str>) -> bool {
        config.add(
            Path::new("netdata.conf"),
            Ok(data.to_vec()),
            true,
            only_section,
        )
    }

    #[test]
    fn files_as_editors_of_windows_write_them() {
        let config = Config::new();
        assert!(add(
            &config,
            b"\xef\xbb\xbf[global]\r\n  hostname = a b \r\n",
            None
        ));
        assert_eq!(config.lookup("global", "hostname").as_deref(), Some("a b"));

        // refused as a whole, so a reload keeps what it had
        for mark in [[0xff, 0xfe], [0xfe, 0xff]] {
            let file = [&mark[..], b"[\0g\0]\0"].concat();
            assert!(!add(&config, &file, Some("global")));
        }
        assert_eq!(config.lookup("global", "hostname").as_deref(), Some("a b"));
    }
}
