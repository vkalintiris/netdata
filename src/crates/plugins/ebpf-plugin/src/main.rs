// SPDX-License-Identifier: GPL-3.0-or-later
//! The program `ebpf.plugin`; the library of this crate has the explanation.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use app_groups::AppGroups;
use ebpf_plugin::{
    Active, Shared,
    arguments::{Arguments, USAGE},
    config::Configuration,
    kernel::{Kernel, remove_unused_probes},
    modules::{MODULES, about},
    programs::Programs,
    scopes::{
        apps::{self, Apps},
        cgroups::{self, Cgroups},
    },
};
use nd_plugin::{About, End, Environment, ModuleDef, Plugin, Unknown, run};
use nix::sys::resource::{RLIM_INFINITY, Resource, setrlimit};

const ABOUT: About = About {
    name: "ebpf.plugin",
    summary: "What eBPF programs in the kernel count",
    options: USAGE,
    // words of the user in netdata.conf were never a reason to end
    unknown: Unknown::Ignore,
    ..About::DEFAULT
};

/// The exit status when no eBPF program can be used here.
const NOT_HERE: u8 = 2;
/// The exit status when the limit of locked memory cannot be lifted.
const NO_MEMORY: u8 = 3;

fn main() {
    run(&ABOUT, body)
}

fn body(mut plugin: Plugin) -> Result<(), End> {
    let mut arguments = Arguments::default();
    plugin.arguments(|argument, _| Ok(arguments.take(argument)))?;

    let kernel = usable_kernel(&plugin.environment)?;
    // kernels before 5.11 count maps as locked memory
    setrlimit(Resource::RLIMIT_MEMLOCK, RLIM_INFINITY, RLIM_INFINITY).map_err(|error| {
        End::Status(
            NO_MEMORY,
            format!("cannot lift the limit of locked memory: {error}"),
        )
    })?;

    let configuration = Configuration::read(&plugin.environment, &arguments);
    let settings = || configuration.modules.iter().map(|(_, settings)| settings);
    let is_on = |name: &str| configuration.modules.iter().any(|(on, _)| *on == name);
    if let Some(every) = settings().map(|settings| settings.every).min() {
        plugin.update_every = every;
    }
    let mut modules: Vec<ModuleDef<Shared>> = Vec::new();
    if settings().any(|settings| settings.apps) {
        modules.push(apps::MODULE);
    }
    if settings().any(|settings| settings.cgroups) {
        modules.push(cgroups::MODULE);
    }
    let of_kernel = MODULES.iter().filter(|module| is_on(module.name));
    modules.extend(of_kernel.map(|module| module.definition()));
    modules.push(about::MODULE);

    remove_unused_probes();
    let active = configuration.modules.into_iter();
    let shared = Shared {
        programs: Programs::new(kernel, legacy_directory()?, configuration.types),
        modules: active
            .map(|(name, settings)| Active::new(name, settings))
            .collect(),
        apps: Apps::new(app_groups(&plugin.environment)?, plugin.host_path("/proc")),
        cgroups: Cgroups::default(),
        service: service(&plugin.environment),
        internals_monitoring: plugin.environment.internals_monitoring(),
    };
    plugin.collect(&modules, shared)
}

fn usable_kernel(environment: &Environment) -> Result<Kernel, End> {
    let not_here = |why: &str| End::Status(NOT_HERE, why.into());
    let kernel = Kernel::running().map_err(|error| not_here(&error.to_string()))?;
    if kernel.is_rejected(environment) {
        return Err(not_here(
            "this kernel is known to have trouble with eBPF programs",
        ));
    }
    if !kernel.is_supported() {
        return Err(not_here("this kernel is too old for eBPF programs"));
    }
    if !nix::unistd::geteuid().is_root() {
        return Err(not_here("only root can load eBPF programs"));
    }
    Ok(kernel)
}

/// Beside this program: its place says for sure which files belong to it, a variable of the caller does not.
fn legacy_directory() -> Result<PathBuf, End> {
    let program = std::env::current_exe().map_err(End::failed)?;
    Ok(program.parent().unwrap_or(Path::new("/")).join("ebpf.d"))
}

fn app_groups(environment: &Environment) -> Result<AppGroups, End> {
    let file = environment.config_file("apps_groups.conf");
    let directory = file.as_deref().and_then(Path::parent);
    let directory = directory.ok_or_else(|| End::disable("there is no apps_groups.conf"))?;
    AppGroups::read(directory).map_err(|error| End::Disable(format!("apps_groups.conf: {error}")))
}

fn service(environment: &Environment) -> Option<(String, u64)> {
    let directory = environment.get("NETDATA_RUN_DIR")?;
    Some((directory.into(), environment.service_token()?))
}
