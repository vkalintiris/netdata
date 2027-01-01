// SPDX-License-Identifier: GPL-3.0-or-later
//! Which netdata.conf is read, and what happens right after.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::sections::directories::{self, Directories};
use crate::sections::global::{self, Threads};
use crate::{Config, Facts, compat, paths, system};

/// The files netdata.conf came from, for reading a section again.
#[derive(Debug)]
pub struct NetdataConf {
    primary: PathBuf,
    /// The stock file, when `-c` was not given.
    fallback: Option<PathBuf>,
    primary_loaded: AtomicBool,
    /// The primary file is a name of something that this process had open, as `/dev/stdin`: it means another file now.
    once: bool,
}

/// What loading netdata.conf decides.
#[derive(Debug)]
pub struct Startup {
    pub files: NetdataConf,
    /// A file was read. Without one the daemon runs on its defaults.
    pub loaded: bool,
    /// The file has a size limit of old versions for the database, so no default limits in time apply.
    pub legacy_disk_space: bool,
    pub directories: Directories,
    /// The user to drop privileges to.
    pub run_as_user: String,
    pub threads: Threads,
}

/// A path of the command line, which may be written as in a file: on Windows `/etc/x` and `/c/x` are translated, as
/// C on MSYS reads them. Programs beside the daemon take their paths through it too. On Unix it changes nothing.
pub fn path_of_argument(path: &Path) -> PathBuf {
    match (system::install_prefix(), path.to_str()) {
        (Some(prefix), Some(text)) => paths::to_windows(text, prefix).into(),
        _ => path.to_path_buf(),
    }
}

impl NetdataConf {
    /// Reads `file` (`-c`), or else the user netdata.conf, or else the stock one; then applies the old option names
    /// and reads `[directories]` and the first `[global]` options. `overwrite_used` lets the file replace values the
    /// daemon already read, as `-c` does.
    pub fn load(
        config: &Config,
        facts: &Facts,
        file: Option<&Path>,
        overwrite_used: bool,
    ) -> Startup {
        let (files, loaded) = Self::read(config, facts, file, overwrite_used);
        let legacy_disk_space = compat::apply(config);
        let directories = directories::load(config, &facts.paths);
        let run_as_user = global::run_as_user(config, facts);
        let threads = global::threads(config, facts);
        Startup {
            files,
            loaded,
            legacy_disk_space,
            directories,
            run_as_user,
            threads,
        }
    }

    fn read(config: &Config, facts: &Facts, file: Option<&Path>, overwrite: bool) -> (Self, bool) {
        let (primary, fallback, loaded, primary_loaded) = match file {
            Some(file) => {
                // also `-c /etc/netdata/netdata.conf` of a script for the Netdata of MSYS
                let file = &*path_of_argument(file);
                let loaded = config.load_named(file, overwrite);
                if !loaded {
                    tracing::error!("CONFIG: cannot load config file '{}'.", file.display());
                }
                // the daemon changes its directory later
                let primary = std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf());
                (primary, None, loaded, loaded)
            }
            None => {
                let primary = facts.paths.config.join("netdata.conf");
                let stock = facts.paths.stock_config.join("netdata.conf");
                let primary_loaded = config.load(&primary, overwrite);
                let mut loaded = primary_loaded;
                if !loaded {
                    tracing::info!(
                        "CONFIG: cannot load user config '{}'. Will try the stock version.",
                        primary.display()
                    );
                    loaded = config.load(&stock, overwrite);
                    if !loaded {
                        tracing::info!(
                            "CONFIG: cannot load stock config '{}'. Running with internal defaults.",
                            stock.display()
                        );
                    }
                }
                (primary, Some(stock), loaded, primary_loaded)
            }
        };
        let once = file.is_some_and(|file| {
            ["/dev", "/proc"]
                .iter()
                .any(|system| file.starts_with(system))
        });
        let files = Self {
            primary,
            fallback,
            primary_loaded: AtomicBool::new(primary_loaded),
            once,
        };
        (files, loaded)
    }

    /// Reads one section again from the files [`NetdataConf::load`] used.
    pub fn reload_section(&self, config: &Config, section: &str) -> bool {
        if !self.once && config.reload_section(&self.primary, section) {
            self.primary_loaded.store(true, Ordering::Relaxed);
            return true;
        }
        // the stock file stands in only for a user file that was never read: after that, the stock file, which
        // normally lacks the section, would wipe what the user file gave
        let fallback = self
            .fallback
            .as_ref()
            .filter(|_| !self.primary_loaded.load(Ordering::Relaxed));
        if fallback.is_some_and(|f| config.reload_section(f, section)) {
            return true;
        }
        tracing::warn!(
            "CONFIG: cannot reload section [{section}] from '{}', using the values in memory",
            self.primary.display()
        );
        false
    }
}
