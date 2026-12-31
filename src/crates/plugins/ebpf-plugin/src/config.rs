// SPDX-License-Identifier: GPL-3.0-or-later
//! `ebpf.d.conf` for all modules, and `ebpf.d/<module>.conf` for one. An option of the second wins over the first.

use std::path::{Path, PathBuf};

use nd_config::Config;
use nd_plugin::Environment;

use crate::{arguments::Arguments, core::Way, counters::ProcessLevel, modules::MODULES};

/// Processes that a table has room for, unless the user says otherwise.
const PROCESSES: u32 = 32768;
/// Seconds between samples, when neither the user nor the daemon says.
const EVERY: u32 = 10;

/// Which programs are tried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    /// CO-RE where the kernel describes its types, else legacy.
    #[default]
    Any,
    /// The same: where CO-RE does not work, legacy is better than nothing.
    Core,
    Legacy,
}

/// The settings of one module.
#[derive(Debug)]
pub struct Settings {
    pub every: u32,
    /// Count failed calls too.
    pub errors: bool,
    pub apps: bool,
    pub cgroups: bool,
    pub processes: u32,
    pub level: ProcessLevel,
    pub format: Format,
    pub way: Way,
    /// The file of the module, for options of its own.
    pub own: Config,
}

pub struct Configuration {
    /// Those that are switched on, in the order of [`MODULES`].
    pub modules: Vec<(&'static str, Settings)>,
    /// The file with the types of the kernel.
    pub types: PathBuf,
}

const GLOBAL: &str = "global";

impl Configuration {
    pub fn read(environment: &Environment, arguments: &Arguments) -> Self {
        let directories = [
            environment.user_config_dir(),
            environment.stock_config_dir(),
        ];
        // the user's file, also under its old name, replaces the one that came with Netdata
        let file = |names: &[&str]| {
            let config = Config::new();
            let mut paths = directories
                .iter()
                .flat_map(|directory| names.iter().map(|name| directory.join(name)));
            if let Some(path) = paths.find(|path| path.is_file()) {
                config.load(&path, false);
            }
            config
        };
        let all = file(&["ebpf.d.conf", "ebpf.conf"]);
        let modules = MODULES
            .iter()
            .filter(|module| is_on(module.name, module.is_on, &all, arguments))
            .map(|module| {
                let own = file(&[&format!("ebpf.d/{}.conf", module.name)]);
                (module.name, Settings::read(&all, own, arguments))
            })
            .collect();
        if all.get("ipc", "integration", "disabled") == "shm" {
            tracing::warn!(
                "ebpf-go.plugin shares data with other plugins, this one does not: ignoring [ipc] integration"
            );
        }
        if !all.get_bool(GLOBAL, "maps per core", true) {
            tracing::info!(
                "each processor has its own counters always: ignoring `maps per core = no`"
            );
        }
        let types = all.get(GLOBAL, "btf path", "/sys/kernel/btf");
        Self {
            modules,
            types: Path::new(&types).join("vmlinux"),
        }
    }
}

fn is_on(name: &str, default: bool, all: &Config, arguments: &Arguments) -> bool {
    if arguments.modules.is_empty() {
        all.get_bool("ebpf programs", name, default)
    } else {
        arguments.modules.contains(&name)
    }
}

impl Settings {
    fn read(all: &Config, own: Config, arguments: &Arguments) -> Self {
        let text = |name: &str| {
            let text = own
                .lookup(GLOBAL, name)
                .or_else(|| all.lookup(GLOBAL, name));
            text.map(|text| text.to_ascii_lowercase())
        };
        let on = |name: &str, default: bool| {
            own.get_bool(GLOBAL, name, all.get_bool(GLOBAL, name, default))
        };
        let number = |name: &str, default: u32| {
            let common = all.get_number(GLOBAL, name, default.into());
            let number = u32::try_from(own.get_number(GLOBAL, name, common));
            number.ok().filter(|number| *number > 0).unwrap_or(default)
        };
        // the older name of the option, which only the common file had
        let load_mode = text("ebpf load mode").or_else(|| all.lookup(GLOBAL, "load"));
        Self {
            every: number("update every", arguments.every.unwrap_or(EVERY)),
            errors: arguments.errors || matches!(load_mode.as_deref(), Some("return" | "dev")),
            apps: arguments.apps
                || (!all.get_bool(GLOBAL, "disable apps", false) && on("apps", true)),
            cgroups: arguments.cgroups.unwrap_or_else(|| on("cgroups", false)),
            processes: number("pid table size", PROCESSES),
            level: match text("collect pid").as_deref() {
                Some("parent") => ProcessLevel::Parent,
                Some("all") => ProcessLevel::All,
                _ => ProcessLevel::RealParent,
            },
            format: arguments.format.unwrap_or_else(|| {
                format(
                    text("ebpf type format").as_deref(),
                    text("ebpf object flavor").as_deref(),
                )
            }),
            way: match text("ebpf co-re tracing").as_deref() {
                Some("probe") => Way::Probe,
                Some("tracepoint") => Way::Tracepoint,
                _ => Way::Trampoline,
            },
            own,
        }
    }

    pub fn per_process(&self) -> bool {
        self.apps || self.cgroups
    }

    /// The entries of the table of processes. Those that count under the id of a relative need fewer.
    pub fn process_entries(&self, level: ProcessLevel) -> u32 {
        match level {
            _ if !self.per_process() => 1,
            _ if self.processes != PROCESSES => self.processes,
            ProcessLevel::RealParent => PROCESSES / 3,
            ProcessLevel::Parent => PROCESSES / 2,
            ProcessLevel::All => PROCESSES,
        }
    }
}

/// `ebpf object flavor` speaks of ways to send events, which these programs do not do; it only counts where it means the legacy files.
fn format(format: Option<&str>, flavor: Option<&str>) -> Format {
    match (format, flavor) {
        (Some("co-re"), _) => Format::Core,
        (Some("legacy"), _) | (_, Some("legacy" | "tracing")) => Format::Legacy,
        _ => Format::Any,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn read(files: &[(&str, &str)], arguments: &Arguments) -> Configuration {
        let user = tempfile::tempdir().unwrap();
        fs::create_dir(user.path().join("ebpf.d")).unwrap();
        for (name, text) in files {
            fs::write(user.path().join(name), text).unwrap();
        }
        let stock = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../collectors/ebpf.plugin"
        );
        let environment = Environment::of([
            ("NETDATA_USER_CONFIG_DIR", user.path().to_str().unwrap()),
            ("NETDATA_STOCK_CONFIG_DIR", stock),
        ]);
        Configuration::read(&environment, arguments)
    }

    fn names(configuration: &Configuration) -> Vec<&str> {
        configuration
            .modules
            .iter()
            .map(|(name, _)| *name)
            .collect()
    }

    #[test]
    fn the_files_that_are_installed() {
        let configuration = read(&[], &Arguments::default());
        assert_eq!(names(&configuration), ["mount", "oomkill"]);
        assert_eq!(configuration.types, Path::new("/sys/kernel/btf/vmlinux"));
        let settings = &configuration.modules[0].1;
        assert_eq!((settings.every, settings.errors), (10, false));
        assert_eq!((settings.apps, settings.cgroups), (false, false));
        assert_eq!(
            (settings.format, settings.way),
            (Format::Any, Way::Trampoline)
        );
        assert_eq!(settings.process_entries(settings.level), 1);
    }

    #[test]
    fn the_file_of_a_module_wins() {
        let configuration = read(
            &[
                (
                    "ebpf.d.conf",
                    "[global]\nupdate every = 5\napps = yes\nebpf load mode = return\n[ebpf programs]\nswap=yes\n",
                ),
                (
                    "ebpf.d/swap.conf",
                    "[global]\nupdate every = 7\napps = no\ncgroups = yes\ncollect pid = all\nebpf co-re tracing = probe\npid table size = 100\n",
                ),
            ],
            &Arguments::default(),
        );
        let settings = |name| {
            &configuration
                .modules
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap()
                .1
        };
        let swap = settings("swap");
        assert_eq!((swap.every, swap.apps, swap.cgroups), (7, false, true));
        assert_eq!(
            (swap.process_entries(swap.level), swap.way),
            (100, Way::Probe)
        );
        assert!(swap.errors);
        let process = settings("process");
        assert_eq!(
            (process.every, process.apps, process.cgroups),
            (5, true, false)
        );
        assert_eq!(process.process_entries(process.level), PROCESSES / 3);
    }

    #[test]
    fn the_arguments_win() {
        let mut arguments = Arguments::default();
        for argument in ["3", "vfs", "--all", "--legacy"] {
            arguments.take(argument);
        }
        let configuration = read(&[("ebpf.d.conf", "[global]\napps = no\n")], &arguments);
        assert_eq!(names(&configuration), ["vfs"]);
        let settings = &configuration.modules[0].1;
        assert_eq!((settings.apps, settings.cgroups), (true, true));
        assert_eq!((settings.format, settings.every), (Format::Legacy, 3));
    }

    #[test]
    fn the_flavor_counts_only_without_a_format() {
        assert_eq!(format(Some("auto"), Some("tracing")), Format::Legacy);
        assert_eq!(format(Some("co-re"), Some("legacy")), Format::Core);
        assert_eq!(format(None, Some("ring buffer")), Format::Any);
    }
}
