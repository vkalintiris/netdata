// SPDX-License-Identifier: GPL-3.0-or-later
//! Which files make up the configuration.
//!
//! If the system has a configuration of its own (`sensors3.conf`, `sensors.conf` or `sensors.d` in
//! `/etc`), that is it, as for `sensors(1)`. Else netdata's `sensors3.conf`: one that the user
//! made, or the one that ships with netdata.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use super::{Config, Warning};

/// Where to look.
#[derive(Debug, Clone)]
pub struct ConfigDirs {
    /// `/etc`
    pub system: PathBuf,
    /// The user's configuration directory of netdata (`NETDATA_CONFIG_DIR`).
    pub netdata_user: PathBuf,
    /// The stock configuration directory of netdata (`NETDATA_STOCK_CONFIG_DIR`).
    pub netdata_stock: PathBuf,
}

impl Config {
    /// Reads the configuration. What cannot be read or understood is left out with a warning, so
    /// that a mistake in one line does not cost the sensors.
    pub fn load(dirs: &ConfigDirs) -> (Config, Vec<Warning>) {
        let mut config = Config::default();
        let mut warnings = Vec::new();

        for file in dirs.files(&mut warnings) {
            match fs::read(&file) {
                Ok(text) => config.parse(&file, &text, &mut warnings),
                Err(error) => warnings.push(unreadable(file, &error)),
            }
        }

        (config, warnings)
    }
}

fn unreadable(file: PathBuf, error: &io::Error) -> Warning {
    Warning {
        file,
        line: 0,
        message: format!("cannot read: {error}"),
    }
}

impl ConfigDirs {
    fn files(&self, warnings: &mut Vec<Warning>) -> Vec<PathBuf> {
        let main = self.system.join("sensors3.conf");
        let old = self.system.join("sensors.conf");
        let dir = self.system.join("sensors.d");

        if File::open(&main).is_err() && File::open(&old).is_err() && fs::read_dir(&dir).is_err() {
            let netdata = [
                self.netdata_user.join("../sensors3.conf"),
                self.netdata_user.join("sensors3.conf"),
                self.netdata_stock.join("sensors3.conf"),
            ];
            if let Some(file) = netdata.into_iter().find(|file| File::open(file).is_ok()) {
                return vec![file];
            }
        }

        // The old name counts only if there is nothing under the new one.
        let mut files: Vec<PathBuf> = [main, old]
            .into_iter()
            .find(
                |file| !matches!(fs::metadata(file), Err(e) if e.kind() == io::ErrorKind::NotFound),
            )
            .into_iter()
            .collect();
        files.extend(drop_ins(&dir, warnings));
        files
    }
}

/// The files of `sensors.d` in the order of their names, without hidden ones.
fn drop_ins(dir: &Path, warnings: &mut Vec<Warning>) -> Vec<PathBuf> {
    let listing = fs::read_dir(dir).and_then(|listing| {
        listing
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()
    });
    let mut names = match listing {
        Ok(names) => names,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            warnings.push(unreadable(dir.to_owned(), &error));
            return Vec::new();
        }
    };
    names.retain(|name| !name.as_encoded_bytes().starts_with(b"."));
    names.sort();
    names
        .into_iter()
        .map(|name| dir.join(name))
        .filter(|path| path.is_file())
        .collect()
}
