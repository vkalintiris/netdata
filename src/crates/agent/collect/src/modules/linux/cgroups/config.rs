// SPDX-License-Identifier: GPL-3.0-or-later
//! The options of `[plugin:cgroups]` that discovery reads, in the order of C.

use std::{path::PathBuf, time::Duration};

use nd_text::pattern::SimplePattern;
use nix::unistd::{AccessFlags, access};

use crate::{Env, Options, Toggle};

use super::{detect, record::Hierarchy};

// People have these in their configuration, and see them in it: every space is as in C. The monitor of a Podman container
// is left out, which C does not do: it has the id of the container, and could take its place in the charts.
const ENABLE_PATHS: &str = " !*/init.scope  !*/libpod-conmon-*  !/system.slice/run-*.scope  *user.slice/docker-* !*user.slice* *.scope  !/machine.slice/*/.control  !/machine.slice/*/payload*  !/machine.slice/*/supervisor  /machine.slice/*.service  */kubepods/pod*/*  */kubepods/*/pod*/*  */*-kubepods-pod*/*  */*-kubepods-*-pod*/*  !*kubepods* !*kubelet*  !*/vcpu*  !*/emulator  !*.mount  !*.partition  !*.service  !*.service/udev  !*.socket  !*.slice  !*.swap  !*.user  !/  !/docker  !*/libvirt  !/lxc  !/lxc/*/*  !/lxc.monitor*  !/lxc.pivot  !/lxc.payload  !*lxcfs.service/.control !/machine  !/qemu  !/system  !/systemd  !/user  * ";
const ENABLE_NAMES: &str = " * ";
const SEARCH: &str = " !*/init.scope  !*-qemu  !*.libvirt-qemu  !/init.scope  !/system  !/systemd  !/user  !/lxc/*/*  !/lxc.monitor  !/lxc.payload/*/*  !/lxc.payload.*  * ";
const RENAME: &str = " !/  !*.mount  !*.socket  !*.partition  /machine.slice/*.service  !*.service  !*.slice  !*.swap  !*.user  !init.scope  !*.scope/vcpu*  !*.scope/emulator  *.scope  *docker*  *lxc*  *qemu*  */kubepods/pod*/*  */kubepods/*/pod*/*  */*-kubepods-pod*/*  */*-kubepods-*-pod*/*  !*kubepods* !*kubelet*  *.libvirt-qemu  * ";
pub(super) const SERVICES: &str = " !/system.slice/*.service/*.service  /system.slice/*.service ";

const PLUGINS: &str = "\"/usr/libexec/netdata/plugins.d\" \"/etc/netdata/custom-plugins.d\"";

pub(super) struct Config {
    pub update_every: u32,
    /// Seconds between two scans.
    pub scan_every: u32,
    pub name_timeout: Option<Duration>,
    pub hierarchy: Hierarchy,
    /// Zero and less allow none.
    pub max_cgroups: usize,
    /// Zero is no limit.
    pub max_depth: usize,
    pub enable_paths: SimplePattern,
    pub enable_names: SimplePattern,
    pub search: SimplePattern,
    /// None when there is no helper that can be run.
    pub name_script: Option<PathBuf>,
    pub network_script: PathBuf,
    pub rename: SimplePattern,
    pub services: SimplePattern,
}

/// The directory of the plugins of Netdata: the first of the list.
fn plugins_dir(env: &Env) -> PathBuf {
    let list = env.section("directories").text("plugins", PLUGINS);
    let list = list.trim_start();
    let first = match list.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => list.split_whitespace().next(),
    };
    first.unwrap_or_default().into()
}

/// The option in `[plugin:cgroups]` for how long `cgroup-name` may take, and its default in seconds.
const NAME_TIMEOUT: (&str, i64) = ("cgroup-name timeout", 120);
/// The variable that tells it to `cgroup-name`. C gives it to all children.
pub(super) const NAME_TIMEOUT_VARIABLE: &str = "NETDATA_CGROUP_NAME_TIMEOUT_MS";

/// The value of the variable; 0 is no limit. The helper reads 32 bits with a sign (`cgroup_name_timeout_ms_from_seconds()`).
pub(super) fn name_timeout_ms(seconds: i64) -> u32 {
    let most = i32::MAX.unsigned_abs();
    let ms = seconds.max(0).saturating_mul(1000);
    u32::try_from(ms).map_or(most, |ms| ms.min(most))
}

/// The variable with its value, for the children of the daemon.
pub fn name_timeout_variable(options: &dyn Options) -> (String, String) {
    let seconds = options.seconds("plugin:cgroups", NAME_TIMEOUT.0, NAME_TIMEOUT.1);
    let value = name_timeout_ms(seconds).to_string();
    (NAME_TIMEOUT_VARIABLE.to_owned(), value)
}

pub(super) fn read(env: &Env) -> Config {
    let options = env.options();
    let timeout = name_timeout_ms(options.seconds(NAME_TIMEOUT.0, NAME_TIMEOUT.1));
    let name_timeout = (timeout > 0).then(|| Duration::from_millis(timeout.into()));
    let host = env.setup.update_every;
    let update_every = options.interval("update every", host, host);
    let scan_every = options.interval("check for new cgroups every", 10, update_every);
    let unified = match options.toggle("use unified cgroups", Toggle::Auto) {
        Toggle::Auto => None,
        set => Some(set == Toggle::Yes),
    };
    let hierarchy = detect::hierarchy(env, unified);
    let limit = |name, default| usize::try_from(options.number(name, default)).unwrap_or(0);
    let max_cgroups = limit("max cgroups to allow", 1000);
    let max_depth = limit("max cgroups depth to monitor", 0);
    let matching = |name, default| SimplePattern::words(options.text(name, default));
    let enable_paths = matching("enable by default cgroups matching", ENABLE_PATHS);
    let enable_names = matching("enable by default cgroups names matching", ENABLE_NAMES);
    let search = matching("search for cgroups in subpaths matching", SEARCH);

    let plugins = plugins_dir(env);
    let default = plugins.join("cgroup-name");
    let mut name_script = options.path("script to get cgroup names", &default);
    // the helper was a shell script, and configurations still name it
    if name_script == plugins.join("cgroup-name.sh") {
        tracing::info!("using '{}' for the old script", default.display());
        name_script = default;
    }
    let runs =
        !name_script.as_os_str().is_empty() && access(&name_script, AccessFlags::X_OK).is_ok();
    if !runs {
        tracing::error!(
            "'{}' cannot be run; cgroups are not renamed",
            name_script.display()
        );
    }
    let network_script = options.path(
        "script to get cgroup network interfaces",
        &plugins.join("cgroup-network"),
    );
    let rename = matching("run script to rename cgroups matching", RENAME);
    let services = matching("cgroups to match as systemd services", SERVICES);
    Config {
        update_every,
        scan_every,
        name_timeout,
        hierarchy,
        max_cgroups,
        max_depth,
        enable_paths,
        enable_names,
        search,
        name_script: runs.then_some(name_script),
        network_script,
        rename,
        services,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_time_for_a_name_fits_in_32_bits() {
        let given = [-1, 0, 120, 2_147_483, 2_147_484, i64::MAX];
        let expected = [0, 0, 120_000, 2_147_483_000, 2_147_483_647, 2_147_483_647];
        assert_eq!(given.map(super::name_timeout_ms), expected);
    }
}
