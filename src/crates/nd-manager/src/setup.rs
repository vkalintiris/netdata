// SPDX-License-Identifier: GPL-3.0-or-later

//! What the manager needs to know about the system before it can start anything.

use crate::launcher::{Account, Config};
use crate::policy::Policy;
use crate::start::trusted_path;
use crate::sys::check;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where a release keeps its policy.
pub const POLICY_FILE: &str = "usr/lib/netdata/nd-manager/policy.json";

/// Below the 3 seconds after which the Agent gives up on its plugins when it stops.
const STOP_GRACE: Duration = Duration::from_millis(2500);

type Variables = BTreeMap<String, String>;

/// Where the parts of an installation are that no release holds. The Agent finds them by its own configuration, so a
/// system that changes them there must also set the variable for the service.
const STATE: [(&str, &str); 5] = [
    ("NETDATA_USER_CONFIG_DIR", "/etc/netdata"),
    ("NETDATA_CACHE_DIR", "/var/cache/netdata"),
    ("NETDATA_LIB_DIR", "/var/lib/netdata"),
    ("NETDATA_LOG_DIR", "/var/log/netdata"),
    ("NETDATA_RUN_DIR", "/run/netdata"),
];

const RELEASE: [(&str, &str); 3] = [
    ("NETDATA_PLUGINS_DIR", "usr/libexec/netdata/plugins.d"),
    ("NETDATA_STOCK_CONFIG_DIR", "usr/lib/netdata/conf.d"),
    ("NETDATA_STOCK_DATA_DIR", "usr/share/netdata"),
];

/// Reads the policy of the release in `dir`, which can be a link to it. The configuration names the directory itself, so
/// an update that moves the link does not mix two releases.
pub fn configure(dir: &Path, user: &str) -> Result<Config, String> {
    let release = trusted_path(&std::path::absolute(dir).map_err(|e| e.to_string())?)?;
    let file = trusted_path(&release.join(POLICY_FILE))?;
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let policy = Policy::from_json(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let (netdata, home) = account(user)?;
    // Variables that are not text cannot be sent in a request either.
    let service_env: Variables = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let env = environment(&service_env, &release, &home);
    Ok(Config {
        policy,
        netdata,
        directory: PathBuf::from(&env["NETDATA_USER_CONFIG_DIR"]),
        release,
        env,
        service_env,
        stop_grace: STOP_GRACE,
    })
}

/// What every program gets.
fn environment(service: &Variables, release: &Path, home: &str) -> Variables {
    let set = |name: &str| service.get(name).filter(|v| !v.is_empty()).cloned();
    let mut env = BTreeMap::new();
    let mut put = |name: &str, value: String| _ = env.insert(name.to_string(), value);

    // The programs parse the output of others.
    put("LC_ALL", "C".into());
    put("TZ", set("TZ").unwrap_or_else(|| ":/etc/localtime".into()));
    put("HOME", home.into());
    // With glibc, more arenas make the plugins that have threads larger and no faster.
    put("MALLOC_ARENA_MAX", "1".into());

    let own = Some(release.join("bin")).filter(|dir| dir.is_dir());
    let own = own.map(|dir| format!("{}:", dir.display()));
    put(
        "PATH",
        format!(
            "{}{}:/sbin:/usr/sbin:/usr/local/bin:/usr/local/sbin",
            own.unwrap_or_default(),
            set("PATH").unwrap_or_else(|| "/bin:/usr/bin".into())
        ),
    );
    for (name, default) in STATE {
        put(name, set(name).unwrap_or_else(|| default.into()));
    }
    for (name, path) in RELEASE {
        put(name, release.join(path).display().to_string());
    }
    // Where the host is mounted in a container, how to tell that stderr is the journal, and that this is Kubernetes.
    for name in [
        "NETDATA_HOST_PREFIX",
        "JOURNAL_STREAM",
        "INVOCATION_ID",
        "KUBERNETES_SERVICE_HOST",
        "KUBERNETES_SERVICE_PORT",
    ] {
        if let Some(value) = set(name) {
            put(name, value);
        }
    }
    env
}

/// The ids of a user and its home directory.
pub fn account(name: &str) -> Result<(Account, String), String> {
    let c_name = CString::new(name).map_err(|e| e.to_string())?;
    // SAFETY: getpwnam() returns NULL or a record that is valid until the next such call, and no other thread exists
    // yet. getgrouplist() gets the size of the list it fills.
    unsafe {
        let user = libc::getpwnam(c_name.as_ptr());
        if user.is_null() {
            return Err(format!(
                "the user '{name}' does not exist: create it as a system user, or name another one with --user"
            ));
        }
        let (uid, gid) = ((*user).pw_uid, (*user).pw_gid);
        if uid == 0 || gid == 0 {
            return Err(format!(
                "the user '{name}' has the privileges of root, and the Agent runs without them: name another one with --user"
            ));
        }
        let home = CStr::from_ptr((*user).pw_dir)
            .to_string_lossy()
            .into_owned();
        let mut groups = vec![0; 64];
        loop {
            let mut count = groups.len() as libc::c_int;
            let found = libc::getgrouplist(c_name.as_ptr(), gid, groups.as_mut_ptr(), &mut count);
            if found >= 0 {
                groups.truncate(count as usize);
                break;
            }
            // musl returns the number it needs, glibc too, but neither has to.
            let more = groups.len() * 2;
            if more > 1 << 16 {
                return Err(format!("the user '{name}' is in too many groups"));
            }
            groups.resize(more.max(count as usize), 0);
        }
        Ok((Account { uid, gid, groups }, home))
    }
}

/// What the Agent did for the plugins it started itself: files that others cannot read, and as many of them open as
/// the service allows.
pub fn prepare_process() -> io::Result<()> {
    // SAFETY: the limit is valid for reading and writing.
    unsafe {
        libc::umask(0o007);
        let mut limit: libc::rlimit = std::mem::zeroed();
        check(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit))?;
        limit.rlim_cur = limit.rlim_max;
        check(libc::setrlimit(libc::RLIMIT_NOFILE, &limit)).map(|_| ())
    }
}

/// The exit code that tells a service manager how the Agent ended: its own, or as a shell does for signals.
pub fn exit_code(wait_status: i32) -> i32 {
    if libc::WIFEXITED(wait_status) {
        libc::WEXITSTATUS(wait_status)
    } else {
        128 + libc::WTERMSIG(wait_status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variables(list: &[(&str, &str)]) -> Variables {
        let owned = list.iter().map(|(n, v)| (n.to_string(), v.to_string()));
        owned.collect()
    }

    #[test]
    fn programs_get_what_the_agent_gave_them() {
        let service = variables(&[
            ("PATH", "/bin"),
            ("NETDATA_LIB_DIR", "/data/lib"),
            ("NETDATA_LOG_DIR", ""),
            ("NETDATA_PLUGINS_DIR", "/elsewhere"),
            ("SECRET", "x"),
            ("LD_PRELOAD", "/x.so"),
        ]);
        let env = environment(&service, Path::new("/releases/1/tree"), "/var/lib/netdata");
        for (name, value) in [
            ("LC_ALL", "C"),
            ("TZ", ":/etc/localtime"),
            ("HOME", "/var/lib/netdata"),
            (
                "PATH",
                "/bin:/sbin:/usr/sbin:/usr/local/bin:/usr/local/sbin",
            ),
            ("NETDATA_LIB_DIR", "/data/lib"),
            ("NETDATA_LOG_DIR", "/var/log/netdata"),
            (
                "NETDATA_PLUGINS_DIR",
                "/releases/1/tree/usr/libexec/netdata/plugins.d",
            ),
        ] {
            assert_eq!(env.get(name).map(String::as_str), Some(value), "{name}");
        }
        assert!(!env.contains_key("SECRET") && !env.contains_key("LD_PRELOAD"));
        assert!(!env.contains_key("NETDATA_HOST_PREFIX"));
    }

    #[test]
    fn exit_codes() {
        assert_eq!(exit_code(3 << 8), 3);
        assert_eq!(exit_code(libc::SIGTERM), 143);
    }

    #[test]
    fn accounts_with_root_privileges_are_refused() {
        assert!(account("root").is_err_and(|e| e.contains("privileges of root")));
        let missing = account("no-such-user").err().unwrap();
        assert!(missing.contains("does not exist") && missing.contains("--user"));
    }
}
