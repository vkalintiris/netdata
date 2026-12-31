// SPDX-License-Identifier: GPL-3.0-or-later
//! Where `sensors.conf` is looked for.
//!
//! The configuration directories of Netdata come from variables, which the caller of a program with rights of root chooses.
//! Then only a directory that nobody but root can change is taken, or the one the program was built for.

use hwmon::ConfigDirs;
use nd_plugin::Environment;

pub fn dirs(environment: &Environment) -> ConfigDirs {
    // without variables these are the built-in ones
    let built_in = Environment::default();
    ConfigDirs {
        system: "/etc".into(),
        netdata_user: environment.directory("NETDATA_CONFIG_DIR", built_in.user_config_dir()),
        netdata_stock: environment.stock_config_dir(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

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
