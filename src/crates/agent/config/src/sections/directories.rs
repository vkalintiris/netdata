// SPDX-License-Identifier: GPL-3.0-or-later
//! `[directories]`.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use nd_text::split::{Delimiters, split};

use crate::{BuildPaths, Config};

const SECTION: &str = "directories";

/// The most plugin directories the daemon looks into.
const PLUGIN_DIRECTORIES_MAX: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Directories {
    pub config: PathBuf,
    pub stock_config: PathBuf,
    pub stock_data: PathBuf,
    pub log: PathBuf,
    pub web: PathBuf,
    pub cache: PathBuf,
    pub lib: PathBuf,
    pub cloud: PathBuf,
    /// Where external plugins are, the stock directory first.
    pub plugins: Vec<PathBuf>,
}

pub(crate) fn load(config: &Config, build: &BuildPaths) -> Directories {
    let get = |name: &str, default: &Path| config.get_path(SECTION, name, default);
    let user = get("config", &build.config);
    let stock_config = get("stock config", &build.stock_config);
    let stock_data = get("stock data", &build.stock_data);
    let log = get("log", &build.log);
    let web = get("web", &build.web);
    let cache = get("cache", &build.cache);
    let lib = get("lib", &build.varlib);
    let cloud = get("cloud.d", &lib.join("cloud.d"));

    // the default is made of the compiled paths, not of the configured ones
    let default = format!(
        "\"{}\" \"{}\"",
        build.plugins.display(),
        build.config.join("custom-plugins.d").display()
    );
    let mut list = config.get(SECTION, "plugins", &default).into_bytes();
    let plugins = split(&mut list, Delimiters::Config, PLUGIN_DIRECTORIES_MAX)
        .into_iter()
        .map(|word| OsString::from_vec(word.to_vec()).into())
        .collect();

    Directories {
        config: user,
        stock_config,
        stock_data,
        log,
        web,
        cache,
        lib,
        cloud,
        plugins,
    }
}
