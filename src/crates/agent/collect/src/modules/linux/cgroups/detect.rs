// SPDX-License-Identifier: GPL-3.0-or-later
//! Which version of cgroups the host uses, and where it is mounted.

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use nix::sys::statfs::{CGROUP2_SUPER_MAGIC, TMPFS_MAGIC, statfs};

use crate::modules::linux::mountinfo::{self, Mount};
use crate::{Env, Helper, Line, Stop, read_once};

use super::record::Hierarchy;

/// How systemd was built to mount cgroups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Systemd {
    Legacy,
    Hybrid,
    Unified,
}

const SYSTEMD_PATIENCE: Duration = Duration::from_secs(3);

fn ask_systemd(program: &str, stop: &Stop) -> Option<Systemd> {
    let mut command = Command::new(program);
    command.arg("--version");
    let mut helper = Helper::spawn(command, stop).ok()?;
    let deadline = Some(Instant::now() + SYSTEMD_PATIENCE);
    let mut answer = None;
    loop {
        match helper.line(deadline) {
            Ok(Line::Is(line)) => {
                let Some((_, value)) = line.split_once("default-hierarchy=") else {
                    continue;
                };
                let end = value.find(|c: char| !c.is_ascii_alphabetic());
                answer = match value.get(..end.unwrap_or(value.len())) {
                    Some("legacy") => Some(Systemd::Legacy),
                    Some("hybrid") => Some(Systemd::Hybrid),
                    Some("unified") => Some(Systemd::Unified),
                    _ => None,
                };
            }
            Ok(Line::End) => break,
            _ => return None,
        }
    }
    let ended = helper.finish(SYSTEMD_PATIENCE).ok()??;
    ended.success().then_some(())?;
    answer
}

/// What tells the version when the filesystem of `/sys/fs/cgroup` does not. Whatever fails counts as version 1.
fn unified_by_hints(
    filesystems: Option<&str>,
    systemd: impl FnOnce() -> Option<Systemd>,
    command_line: impl FnOnce() -> Option<String>,
) -> bool {
    if !filesystems.is_some_and(|text| text.contains("cgroup2")) {
        return false;
    }
    // hybrid counts as version 1, which has more
    if systemd() != Some(Systemd::Unified) {
        return false;
    }
    command_line().is_some_and(|line| !line.contains("systemd.unified_cgroup_hierarchy=0"))
}

fn unified(env: &Env) -> bool {
    // a tmpfs holds the controllers of version 1, also when version 2 is mounted within
    match statfs(&env.host_path("/sys/fs/cgroup")).map(|info| info.filesystem_type()) {
        Ok(CGROUP2_SUPER_MAGIC) => return true,
        Ok(TMPFS_MAGIC) => return false,
        _ => {}
    }
    tracing::info!("cannot tell the version of cgroups from the filesystem, guessing");
    let read = |path| read_once(&env.host_path(path)).ok();
    unified_by_hints(
        read("/proc/filesystems").as_deref(),
        || {
            ask_systemd("systemd", env.stop())
                .or_else(|| ask_systemd("/usr/lib/systemd/systemd", env.stop()))
        },
        || read("/proc/cmdline"),
    )
}

/// A mount point as it is seen from here.
fn seen_at(env: &Env, point: &str) -> PathBuf {
    if Path::new(point).starts_with(&env.setup.host_prefix)
        && !env.setup.host_prefix.as_os_str().is_empty()
    {
        point.into()
    } else {
        env.host_path(point)
    }
}

fn base(env: &Env, mount: Option<&Mount>, name: &str, default: &str) -> PathBuf {
    let point = match mount {
        Some(mount) => &mount.point,
        None => {
            tracing::error!("cannot find the mount of {name}; assuming {default}");
            default
        }
    };
    seen_at(env, point)
}

/// `use`: the option `use unified cgroups`, or None for `auto`.
pub(super) fn hierarchy(env: &Env, r#use: Option<bool>) -> Hierarchy {
    let unified = r#use.unwrap_or_else(|| unified(env));
    tracing::info!("unified cgroups: {unified}");
    let mounts = mountinfo::read(env).unwrap_or_default();
    let of = |filesystem: &str, option: &str, source: &str| {
        let is = |mount: &&Mount| mount.filesystem == filesystem;
        mounts
            .iter()
            .filter(is)
            .find(|mount| mount.has_super_option(option))
            .or_else(|| {
                mounts
                    .iter()
                    .filter(is)
                    .find(|mount| mount.source == source)
            })
    };
    if unified {
        let mount = of("cgroup2", "rw", "cgroup");
        return Hierarchy::Unified(Some(base(env, mount, "cgroup2", "/sys/fs/cgroup")));
    }
    let controller = |name: &str| {
        let default = format!("/sys/fs/cgroup/{name}");
        base(env, of("cgroup", name, name), name, &default)
    };
    Hierarchy::Legacy {
        cpuacct: Some(controller("cpuacct")),
        cpuset: controller("cpuset"),
        blkio: Some(controller("blkio")),
        memory: Some(controller("memory")),
        pids: controller("pids"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hints_of_the_version() {
        let filesystems = Some("nodev\tcgroup\nnodev\tcgroup2\n");
        let ask = |systemd, line: &str| {
            unified_by_hints(filesystems, || systemd, || Some(line.to_owned()))
        };
        assert!(ask(Some(Systemd::Unified), "quiet"));
        assert!(!ask(
            Some(Systemd::Unified),
            "systemd.unified_cgroup_hierarchy=0"
        ));
        assert!(!ask(Some(Systemd::Hybrid), "quiet"));
        assert!(!ask(Some(Systemd::Legacy), "quiet"));
        assert!(!ask(None, "quiet"));
        let none = || None;
        assert!(!unified_by_hints(
            Some("nodev\tcgroup\n"),
            || Some(Systemd::Unified),
            none
        ));
        assert!(!unified_by_hints(None, || Some(Systemd::Unified), none));
    }
}
