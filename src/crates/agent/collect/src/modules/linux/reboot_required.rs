// SPDX-License-Identifier: GPL-3.0-or-later
//! The flag that Debian and its relatives leave when an update wants the host to boot again.

use std::{fs, os::unix::fs::MetadataExt, path::Path, path::PathBuf};

use nix::unistd::{AccessFlags, access};

use super::proc_module;
use crate::{ChartDef, Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start, dim};

pub(super) const MODULE: ModuleDef = proc_module(
    "/run/reboot_required",
    "reboot-required",
    Start::Module(start),
);

/// Whether it is required.
type Flag = bool;

static CHARTS: [ChartDef<Flag>; 1] = [ChartDef {
    type_id: "system",
    id: "post_update_reboot_status",
    family: "uptime",
    title: "Post-Update Reboot Status",
    units: "status",
    priority: 1010,
    dims: &[
        dim("not_required").absolute(|required| (!*required).into()),
        dim("required").absolute(|required| (*required).into()),
    ],
    ..ChartDef::LINE
}];

struct Reboot {
    flag: PathBuf,
    charts: Charts<Flag>,
}

fn is_mount_point(path: &Path) -> bool {
    let device = |path: &Path| fs::metadata(path).map(|m| m.dev()).ok();
    matches!((device(path), device(&path.join(".."))), (Some(a), Some(b)) if a != b)
}

/// In a container, the `/var/run` of the host must be there. On a host, only those with `dpkg` use the flag.
fn applies(env: &Env) -> bool {
    if std::env::var_os("NETDATA_LISTENER_PORT").is_some() {
        !env.setup.host_prefix.as_os_str().is_empty() && is_mount_point(&env.host_path("/var/run"))
    } else {
        access("/usr/bin/dpkg", AccessFlags::X_OK).is_ok()
    }
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    if !applies(env) {
        return Err(Failure::disable("this host does not use the flag"));
    }
    Ok(Box::new(Reboot::new(env)))
}

impl Reboot {
    fn new(env: &Env) -> Self {
        Self {
            flag: env.host_path("/var/run/reboot-required"),
            charts: env.table(&CHARTS).charts(Instance::default()),
        }
    }
}

impl Module for Reboot {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let required = self.flag.exists();
        self.charts.update(cx, &required);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemoryOptions, Recorder, Setup, Tick};

    #[test]
    fn the_flag_comes_and_goes() {
        let host = tempfile::TempDir::new().unwrap();
        let setup = Setup::bare(MemoryOptions::new([]), host.path().into(), 1);
        let mut module = Reboot::new(&setup.env(&MODULE));
        let recorder = Recorder::new();
        let cx = Cx {
            sink: &*recorder,
            tick: Tick::read(1),
        };
        let values = || {
            let chart = recorder.chart("system.post_update_reboot_status");
            chart.map(|c| (c.value("not_required"), c.value("required")))
        };
        module.collect(&cx).unwrap();
        assert_eq!(values(), Some((Some(1), Some(0))));

        fs::create_dir_all(host.path().join("var/run")).unwrap();
        fs::write(host.path().join("var/run/reboot-required"), "").unwrap();
        module.collect(&cx).unwrap();
        assert_eq!(values(), Some((Some(0), Some(1))));
    }
}
