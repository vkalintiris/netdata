// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Where a program of the operating system is, for a plugin whose caller must not decide it.
const SAFE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Variables without the prefix `NETDATA_` that are kept.
const OTHERS: [&str; 2] = ["INVOCATION_ID", "JOURNAL_STREAM"];

macro_rules! built {
    ($name:literal, $default:literal) => {
        match option_env!($name) {
            Some(path) => path,
            None => $default,
        }
    };
}

/// What the daemon told the plugin by variables. The process itself has none any more.
#[derive(Clone, Debug, Default)]
pub struct Environment {
    variables: BTreeMap<String, String>,
    /// The caller may have fewer rights than the program.
    privileged: bool,
}

impl Environment {
    /// Of this process: all of `NETDATA_*`, and those that `also` names.
    pub(crate) fn read(also: &[&str]) -> Self {
        let wanted = |name: &str| {
            name.starts_with("NETDATA_") || OTHERS.contains(&name) || also.contains(&name)
        };
        let privileged = nd_sys::unix::has_rights_of_its_file();
        let variables = std::env::vars_os().filter_map(|(name, value)| {
            let name = name.into_string().ok()?;
            let value = value.into_string().ok()?;
            let keep = wanted(&name) || (name == "PATH" && !privileged);
            (keep && !value.is_empty()).then_some((name, value))
        });
        Self {
            variables: variables.collect(),
            privileged,
        }
    }

    /// For tests.
    pub fn of<'a>(variables: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let own = |(name, value): (&str, &str)| (name.to_owned(), value.to_owned());
        Self {
            variables: variables.into_iter().map(own).collect(),
            privileged: false,
        }
    }

    /// One variable. None when it is not set, empty, or was not asked for in [`About::variables`](crate::About::variables).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.variables.get(name).map(String::as_str)
    }

    /// The number by which processes of the same agent know each other, for the services between them. None when no daemon
    /// started us.
    pub fn service_token(&self) -> Option<u64> {
        nd_text::uuid::service_token(self.get("NETDATA_INVOCATION_ID")?)
    }

    /// The program has rights that its caller may not have, from its file. Then paths that the caller gives need care.
    pub fn is_privileged(&self) -> bool {
        self.privileged
    }

    /// Whether the plugin makes charts about itself.
    pub fn internals_monitoring(&self) -> bool {
        self.get("NETDATA_INTERNALS_MONITORING") != Some("NO")
    }

    /// What the logger may use. It opens these paths before anything else is checked.
    pub(crate) fn for_logs(&self, name: &str) -> Option<&str> {
        let value = self.get(name)?;
        let path = Path::new(value);
        let is_safe = match name {
            "NETDATA_HOST_PREFIX" => self.is_trusted(path),
            "NETDATA_SYSTEMD_JOURNAL_PATH" => path.parent().is_some_and(|dir| self.is_trusted(dir)),
            _ => true,
        };
        is_safe.then_some(value)
    }

    /// The caller cannot put something of its own there.
    fn is_trusted(&self, dir: &Path) -> bool {
        !self.privileged
            || (nd_sys::unix::open_directory_of_root(dir).is_some()
                && !dir.ancestors().any(may_have_hidden_rights))
    }

    /// The directory that a variable names. Another caller than root can only choose one that root alone can change, or
    /// the default.
    pub fn directory(&self, name: &str, default: impl Into<PathBuf>) -> PathBuf {
        let default = default.into();
        match self.get(name).map(Path::new) {
            Some(given) if given == default || self.is_trusted(given) => given.into(),
            Some(given) => {
                let given = given.display();
                tracing::error!(
                    "not using {name}: {given} is no plain path that only root can change"
                );
                default
            }
            None => default,
        }
    }

    /// The directory where the user changes configuration files.
    pub fn user_config_dir(&self) -> PathBuf {
        let default = built!("NETDATA_BUILD_CONFIG_DIR", "/etc/netdata");
        self.directory("NETDATA_USER_CONFIG_DIR", default)
    }

    /// The directory of the configuration files that came with Netdata.
    pub fn stock_config_dir(&self) -> PathBuf {
        let default = built!("NETDATA_BUILD_STOCK_CONFIG_DIR", "/usr/lib/netdata/conf.d");
        self.directory("NETDATA_STOCK_CONFIG_DIR", default)
    }

    /// A configuration file: that of the user, else the one that came with Netdata.
    pub fn config_file(&self, name: &str) -> Option<PathBuf> {
        [self.user_config_dir(), self.stock_config_dir()]
            .into_iter()
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    }

    /// What programs get that the plugin starts.
    pub fn of_children(&self) -> Vec<(String, OsString)> {
        let mut all: Vec<_> = self
            .variables
            .iter()
            .filter(|(name, _)| *name != "PATH")
            .map(|(name, value)| (name.clone(), value.into()))
            .collect();
        all.push(("LC_ALL".into(), "C".into()));
        let path = self.get("PATH").unwrap_or(SAFE_PATH);
        all.push(("PATH".into(), path.into()));
        all
    }

    /// Where the `/` of the host is. It must have the `/proc` and the `/sys` of a kernel.
    pub(crate) fn host_prefix(&self) -> Result<PathBuf, String> {
        let Some(prefix) = self.get("NETDATA_HOST_PREFIX") else {
            return Ok(PathBuf::new());
        };
        let path = PathBuf::from(prefix);
        let refused =
            |reason: &str| Err(format!("cannot use the host prefix '{prefix}': {reason}"));
        // C programs that get it put it into formats
        if prefix.contains('%') {
            return refused("it contains '%'");
        }
        if !self.is_trusted(&path) {
            return refused("it is no plain path that only root can change");
        }
        match nd_sys::check_host_prefix(prefix) {
            Ok(_) => Ok(path),
            Err(reason) => refused(&reason),
        }
    }
}

/// Whether others may change a directory although its mode says no. On Linux the mode tells it.
#[cfg(target_os = "linux")]
fn may_have_hidden_rights(_: &Path) -> bool {
    false
}

/// An NFSv4 access control list, as on ZFS, can say more than the mode.
#[cfg(target_os = "freebsd")]
fn may_have_hidden_rights(directory: &Path) -> bool {
    exec_helpers::sys::has_nfs4_acl(directory).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_of_the_user_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let (user, stock) = (dir.path().join("user"), dir.path().join("stock"));
        for dir in [&user, &stock] {
            std::fs::create_dir(dir).unwrap();
        }
        let environment = Environment::of([
            ("NETDATA_USER_CONFIG_DIR", user.to_str().unwrap()),
            ("NETDATA_STOCK_CONFIG_DIR", stock.to_str().unwrap()),
        ]);
        assert_eq!(environment.config_file("x.conf"), None);
        std::fs::write(stock.join("x.conf"), "").unwrap();
        assert_eq!(
            environment.config_file("x.conf"),
            Some(stock.join("x.conf"))
        );
        std::fs::write(user.join("x.conf"), "").unwrap();
        assert_eq!(environment.config_file("x.conf"), Some(user.join("x.conf")));
    }

    #[test]
    fn a_prefix_without_a_kernel_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["proc", "sys"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let prefix = |path: &str| Environment::of([("NETDATA_HOST_PREFIX", path)]).host_prefix();
        // FreeBSD has no /proc that must be there
        if cfg!(target_os = "linux") {
            assert!(prefix(dir.path().to_str().unwrap()).is_err());
        }
        assert!(prefix("/%s").unwrap_err().contains('%'));
        assert_eq!(Environment::default().host_prefix(), Ok(PathBuf::new()));
        // in a build container there may be no /sys
        if cfg!(target_os = "linux") && Path::new("/sys/kernel").exists() {
            assert_eq!(prefix("/"), Ok("/".into()));
        }
    }

    #[test]
    fn only_paths_of_root_are_safe() {
        let dir = tempfile::tempdir().unwrap();
        let given = dir.path().to_str().unwrap();
        let journal = dir.path().join("socket");
        let mut environment = Environment::of([
            ("NETDATA_USER_CONFIG_DIR", given),
            ("NETDATA_STOCK_CONFIG_DIR", given),
            ("NETDATA_HOST_PREFIX", given),
            ("NETDATA_SYSTEMD_JOURNAL_PATH", journal.to_str().unwrap()),
            ("NETDATA_LOG_LEVEL", "debug"),
        ]);
        let logs = ["NETDATA_HOST_PREFIX", "NETDATA_SYSTEMD_JOURNAL_PATH"];
        assert_eq!(environment.user_config_dir(), dir.path());
        assert!(logs.iter().all(|name| environment.for_logs(name).is_some()));
        environment.privileged = true;
        assert_ne!(environment.user_config_dir(), dir.path());
        assert_ne!(environment.stock_config_dir(), dir.path());
        assert!(logs.iter().all(|name| environment.for_logs(name).is_none()));
        assert_eq!(environment.for_logs("NETDATA_LOG_LEVEL"), Some("debug"));
        assert!(environment.host_prefix().is_err());
    }

    #[test]
    fn children_get_a_path_and_what_the_daemon_said() {
        let children = Environment::of([("NETDATA_X", "1")]).of_children();
        let get = |name: &str| children.iter().find(|(of, _)| of == name).map(|(_, v)| v);
        assert_eq!(get("NETDATA_X"), Some(&"1".into()));
        assert_eq!(get("PATH"), Some(&SAFE_PATH.into()));
    }
}
