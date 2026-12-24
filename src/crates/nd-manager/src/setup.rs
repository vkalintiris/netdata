// SPDX-License-Identifier: GPL-3.0-or-later

//! What the manager needs to know about the system before it can start anything.

use crate::accounts;
use crate::caps::CapSet;
use crate::launcher::{Account, Config, missing_capabilities};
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

/// Where the Agent looks for its settings if nothing names another place. It is a part of the program.
pub const SETTINGS: &str = built_in(option_env!("NETDATA_BUILD_CONFIG_DIR"), "/etc/netdata");

/// Where the parts of an installation are that no release holds. The Agent finds them by its own configuration, so a
/// system that changes them there must also set the variable for the service. The Agent of an installation from source has
/// other places built in if it has a prefix, and its build gives them to this program too.
const STATE: [(&str, &str); 5] = [
    ("NETDATA_USER_CONFIG_DIR", SETTINGS),
    (
        "NETDATA_CACHE_DIR",
        built_in(option_env!("NETDATA_BUILD_CACHE_DIR"), "/var/cache/netdata"),
    ),
    (
        "NETDATA_LIB_DIR",
        built_in(option_env!("NETDATA_BUILD_LIB_DIR"), "/var/lib/netdata"),
    ),
    (
        "NETDATA_LOG_DIR",
        built_in(option_env!("NETDATA_BUILD_LOG_DIR"), "/var/log/netdata"),
    ),
    ("NETDATA_RUN_DIR", "/run/netdata"),
];

const fn built_in(given: Option<&'static str>, usual: &'static str) -> &'static str {
    match given {
        Some(path) if !path.is_empty() => path,
        _ => usual,
    }
}

const RELEASE: [(&str, &str); 3] = [
    ("NETDATA_PLUGINS_DIR", "usr/libexec/netdata/plugins.d"),
    ("NETDATA_STOCK_CONFIG_DIR", "usr/lib/netdata/conf.d"),
    ("NETDATA_STOCK_DATA_DIR", "usr/share/netdata"),
];

/// Where systems keep their CA certificates: the list of Go, for which `/etc/ssl/certs` would need no variable. The
/// OpenSSL of a release has no path of its own, because the configuration next to it is for the OpenSSL of the system.
const SYSTEM_CERTIFICATES: [&str; 6] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

const RELEASE_CERTIFICATES: &str = "usr/share/netdata/ssl/ca-certificates.crt";

/// One of [`STATE`], by the name of its variable.
pub fn state_directory(variable: &str) -> String {
    let default = STATE.iter().find(|(name, _)| *name == variable);
    let set = std::env::var(variable)
        .ok()
        .filter(|value| !value.is_empty());
    set.unwrap_or_else(|| default.map_or("", |(_, path)| path).into())
}

/// Reads the policy of the release in `dir`, which can be a link to it. The configuration names the directory itself, so
/// an update that moves the link does not mix two releases.
///
/// A container can start this process as any user and with few capabilities. If they are not enough to run programs as
/// other users, all run as that of this process, or as `user` if it is root.
pub fn configure(dir: &Path, user: &str) -> Result<Config, String> {
    let missing = missing_capabilities()?;
    let account = if missing.is_empty() || is_root() {
        account(user)?
    } else {
        own_account()
    };
    let release = trusted_path(&std::path::absolute(dir).map_err(|e| e.to_string())?)?;
    let file = trusted_path(&release.join(POLICY_FILE))?;
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let policy = Policy::from_json(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut config = configuration(policy, &release, account)?;
    config.own_user = Some(missing).filter(|missing| !missing.is_empty());
    Ok(config)
}

/// With a policy that did not come from the files of the release, such as the one that was signed.
pub fn configure_with(policy: Policy, dir: &Path, user: &str) -> Result<Config, String> {
    configuration(policy, dir, account(user)?)
}

fn configuration(
    policy: Policy,
    dir: &Path,
    (netdata, home): (Account, String),
) -> Result<Config, String> {
    let release = trusted_path(&std::path::absolute(dir).map_err(|e| e.to_string())?)?;
    // Variables that are not text cannot be sent in a request either.
    let service_env: Variables = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let mut env = environment(&service_env, &release, &home);
    if let Some(file) = certificates(&service_env, &SYSTEM_CERTIFICATES, &release) {
        env.insert("SSL_CERT_FILE".into(), file);
    }
    Ok(Config {
        policy,
        netdata,
        own_user: None,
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

    // First, so that scripts never mix the commands of two releases, or of a package that was installed before.
    let own = ["bin", "usr/sbin"].map(|dir| release.join(dir));
    let own: String = own
        .iter()
        .filter(|dir| dir.is_dir())
        .map(|dir| format!("{}:", dir.display()))
        .collect();
    put(
        "PATH",
        format!(
            "{own}{}:/sbin:/usr/sbin:/usr/local/bin:/usr/local/sbin",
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

/// The file with the CA certificates that the programs trust, unless the administrator named one: that of the system,
/// or else that of the release.
fn certificates(service: &Variables, system: &[&str], release: &Path) -> Option<String> {
    let set = |name: &str| service.get(name).is_some_and(|value| !value.is_empty());
    if set("SSL_CERT_FILE") || set("SSL_CERT_DIR") {
        return None;
    }
    let usable = |path: &PathBuf| std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0);
    let mut files = system.iter().map(PathBuf::from);
    let file = files.find(usable);
    let file = file.or_else(|| Some(release.join(RELEASE_CERTIFICATES)).filter(usable))?;
    Some(file.display().to_string())
}

/// The ids of a user and its home directory.
pub fn account(name: &str) -> Result<(Account, String), String> {
    let user = accounts::user(name)?.ok_or_else(|| {
        format!(
            "the user '{name}' does not exist: create it as a system user, or name another one with --user"
        )
    })?;
    let (uid, gid) = (user.uid, user.gid);
    if uid == 0 || gid == 0 {
        return Err(format!(
            "the user '{name}' has the privileges of root, and the Agent runs without them: name another one with --user"
        ));
    }
    let c_name = CString::new(name).map_err(|e| e.to_string())?;
    let mut groups = vec![0; 64];
    loop {
        let mut count = groups.len() as libc::c_int;
        // SAFETY: getgrouplist() gets the size of the list it fills.
        let found =
            unsafe { libc::getgrouplist(c_name.as_ptr(), gid, groups.as_mut_ptr(), &mut count) };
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
    for group in accounts::more_groups(name) {
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    Ok((Account { uid, gid, groups }, user.home))
}

/// The user of this process, which needs no entry in /etc/passwd: some platforms give containers random numbers. The group
/// can be that of root, because it is not for the manager to choose.
fn own_account() -> (Account, String) {
    // SAFETY: getpwuid() returns NULL or a record that is valid until the next such call, and no other thread looks up accounts.
    // The others have no preconditions.
    let (uid, gid, home) = unsafe {
        let uid = libc::geteuid();
        let user = libc::getpwuid(uid).as_ref();
        let home = user.map(|user| CStr::from_ptr(user.pw_dir).to_string_lossy().into_owned());
        (uid, libc::getegid(), home)
    };
    let home = home.or_else(|| std::env::var("HOME").ok());
    // It keeps the groups that it has.
    let groups = Vec::new();
    (
        Account { uid, gid, groups },
        home.unwrap_or_else(|| "/".into()),
    )
}

pub fn is_root() -> bool {
    // SAFETY: geteuid() has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Gives up root for good, before there are other threads. It takes less than what the manager needs, and the Agent must
/// not run as root.
pub fn become_user(account: &Account, lacks: CapSet) -> Result<(), String> {
    let Account { uid, gid, groups } = account;
    // SAFETY: the list is valid for its length.
    let changed = unsafe {
        check(libc::setgroups(groups.len() as _, groups.as_ptr()))
            .and_then(|_| check(libc::setresgid(*gid, *gid, *gid)))
            .and_then(|_| check(libc::setresuid(*uid, *uid, *uid)))
    };
    changed.map(drop).map_err(|e| {
        format!(
            "it is root, but lacks these capabilities: {lacks}. It cannot become the user with the number {uid} either ({e}), and the Agent does not run as root: allow them, or start the container as another user, such as with '--user {uid}:{gid}'"
        )
    })
}

/// The user of the downloader. All its processes are killed, so no other may share its number.
pub fn downloader() -> Result<nd_fetch::User, String> {
    const NAME: &str = "netdata-fetch";
    let user = accounts::user(NAME)?.ok_or_else(|| {
        format!(
            "releases are downloaded as the user '{NAME}', which does not exist: install the 'netdata' package again, or create it as a system user with a group of its own"
        )
    })?;
    let (uid, gid) = (user.uid, user.gid);
    if uid == 0 || gid == 0 {
        return Err(format!(
            "the user '{NAME}' has the privileges of root, and downloads must not have them: give it a number and a group of its own"
        ));
    }
    match accounts::user_with(uid)? {
        Some(first) if first.name != NAME => Err(format!(
            "the users '{NAME}' and '{}' have the same number: give '{NAME}' one of its own",
            first.name
        )),
        _ => Ok(nd_fetch::User { uid, gid }),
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
            ("NETDATA_HOST_PREFIX", "/host"),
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
            ("NETDATA_LOG_DIR", STATE[3].1),
            ("NETDATA_HOST_PREFIX", "/host"),
            (
                "NETDATA_PLUGINS_DIR",
                "/releases/1/tree/usr/libexec/netdata/plugins.d",
            ),
        ] {
            assert_eq!(env.get(name).map(String::as_str), Some(value), "{name}");
        }
        assert!(!env.contains_key("SECRET") && !env.contains_key("LD_PRELOAD"));
        let env = environment(&variables(&[]), Path::new("/r"), "/");
        assert!(!env.contains_key("NETDATA_HOST_PREFIX"));
    }

    #[test]
    fn a_build_can_have_other_directories() {
        assert_eq!(built_in(None, "/etc/netdata"), "/etc/netdata");
        assert_eq!(built_in(Some(""), "/etc/netdata"), "/etc/netdata");
        assert_eq!(built_in(Some("/opt/x/etc"), "/etc/netdata"), "/opt/x/etc");
        // The Agent has its own built in, in the same way.
        for (variable, name) in [
            ("NETDATA_USER_CONFIG_DIR", "etc/netdata"),
            ("NETDATA_CACHE_DIR", "var/cache/netdata"),
            ("NETDATA_LIB_DIR", "var/lib/netdata"),
            ("NETDATA_LOG_DIR", "var/log/netdata"),
            ("NETDATA_RUN_DIR", "run/netdata"),
        ] {
            let (_, path) = STATE.iter().find(|(known, _)| *known == variable).unwrap();
            assert!(path.starts_with('/') && path.ends_with(name), "{path}");
        }
    }

    #[test]
    fn certificates_come_from_the_administrator_the_system_or_the_release() {
        let release = std::env::temp_dir().join(format!("nd-manager-certs-{}", std::process::id()));
        let own = release.join(RELEASE_CERTIFICATES);
        let system = release.join("system.pem");
        let empty = release.join("empty.pem");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&empty, "").unwrap();
        let list = [empty.to_str().unwrap(), system.to_str().unwrap()];
        let find = |service: &[(&str, &str)]| certificates(&variables(service), &list, &release);

        assert_eq!(find(&[]), None);
        std::fs::write(&own, "x").unwrap();
        assert_eq!(find(&[]).as_deref(), own.to_str());
        std::fs::write(&system, "x").unwrap();
        assert_eq!(find(&[]).as_deref(), system.to_str());
        assert_eq!(find(&[("SSL_CERT_FILE", "")]).as_deref(), system.to_str());
        assert_eq!(find(&[("SSL_CERT_FILE", "/mine.pem")]), None);
        assert_eq!(find(&[("SSL_CERT_DIR", "/mine")]), None);
        std::fs::remove_dir_all(&release).unwrap();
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
