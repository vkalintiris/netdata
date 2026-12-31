// SPDX-License-Identifier: GPL-3.0-or-later
//! Where `sensors.conf` is looked for.
//!
//! The configuration directories of Netdata come from variables, which the caller of a program with rights of root chooses.
//! Then only a directory that nobody but root can change is taken, or the one the program was built for.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use hwmon::ConfigDirs;
use nd_plugin::Environment;

pub fn dirs(environment: &Environment) -> ConfigDirs {
    // without variables these are the built-in ones
    let built_in = Environment::default();
    let privileged = environment.is_privileged();
    let choose = |name: &str, built_in| chosen(environment.get(name), built_in, privileged);
    ConfigDirs {
        system: "/etc".into(),
        netdata_user: choose("NETDATA_CONFIG_DIR", built_in.user_config_dir()),
        netdata_stock: choose("NETDATA_STOCK_CONFIG_DIR", built_in.stock_config_dir()),
    }
}

fn chosen(given: Option<&str>, built_in: PathBuf, privileged: bool) -> PathBuf {
    let Some(given) = given.map(PathBuf::from) else {
        return built_in;
    };
    if !privileged || given == built_in || is_of_root(&given) {
        return given;
    }
    tracing::warn!(
        "others than root can change {}, using {}",
        given.display(),
        built_in.display()
    );
    built_in
}

/// An absolute path of directories, without links, that only root can change.
fn is_of_root(path: &Path) -> bool {
    path.is_absolute()
        && path.ancestors().all(|part| {
            std::fs::symlink_metadata(part)
                .is_ok_and(|meta| meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o022 == 0)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_privileged_program_takes_only_directories_of_root() {
        let own = tempfile::tempdir().unwrap();
        let own = own.path().to_str().unwrap();
        let built_in = PathBuf::from("/etc/netdata");
        let of = |given, privileged| chosen(given, built_in.clone(), privileged);
        assert_eq!(of(None, true), built_in);
        assert_eq!(of(Some(own), false), Path::new(own));
        assert_eq!(of(Some(own), true), built_in);
        assert_eq!(of(Some("relative"), true), built_in);
        assert_eq!(of(Some("/"), true), Path::new("/"));
    }

    #[test]
    fn unset_variables_give_the_built_in_directories() {
        let dirs = dirs(&Environment::of([("NETDATA_CONFIG_DIR", "/x")]));
        assert_eq!(dirs.netdata_user, Path::new("/x"));
        assert_eq!(
            dirs.netdata_stock,
            Environment::default().stock_config_dir()
        );
    }
}
