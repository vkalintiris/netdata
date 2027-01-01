// SPDX-License-Identifier: GPL-3.0-or-later
//! The build information of `-W buildinfo`, `-W buildinfojson` and the API, under the keys of C. The values describe
//! this build.

use std::env::consts::EXE_SUFFIX;
use std::path::Path;

use nd_text::{JsonOptions, JsonWriter};

use crate::info::{SystemField, SystemInfo};
use crate::system;

mod table;

pub use table::BuildSlot;
use table::{Entry, TABLE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Category {
    Packaging,
    Directories,
    OperatingSystem,
    Hardware,
    Container,
    Feature,
    Database,
    Connectivity,
    Libs,
    Plugins,
    Exporters,
    Developer,
    Runtime,
}

/// Each category with its JSON key and its title on the console.
const CATEGORIES: [(Category, &str, &str); 13] = [
    (Category::Packaging, "package", "Packaging"),
    (Category::Directories, "directories", "Default Directories"),
    (Category::OperatingSystem, "os", "Operating System"),
    (Category::Hardware, "hw", "Hardware"),
    (Category::Container, "container", "Container"),
    (Category::Feature, "features", "Features"),
    (Category::Database, "databases", "Database Engines"),
    (
        Category::Connectivity,
        "connectivity",
        "Connectivity Capabilities",
    ),
    (Category::Libs, "libs", "Libraries"),
    (Category::Plugins, "plugins", "Plugins"),
    (Category::Exporters, "exporters", "Exporters"),
    (
        Category::Developer,
        "debug-n-devel",
        "Debug/Developer Features",
    ),
    (Category::Runtime, "runtime", "Runtime Information"),
];

/// What every Rust build has: the daemon and the collectors compiled into it.
const BUILT_IN: &[BuildSlot] = {
    use BuildSlot as S;
    &[
        S::FeatureBuiltFor,
        S::FeatureCloud,
        S::FeatureHealth,
        S::FeatureStreaming,
        S::FeatureBackfilling,
        S::FeatureReplication,
        S::FeatureStreamingCompression,
        S::FeatureContexts,
        S::FeatureTiering,
        S::FeatureMl,
        S::FeatureAllocator,
        S::DbDbengine,
        S::DbAlloc,
        S::DbRam,
        S::DbNone,
        S::ConnectivityAclk,
        S::ConnectivityHttpdStatic,
        S::ConnectivityNativeHttps,
        S::ConnectivityTlsHostVerify,
        S::LibLz4,
        S::LibZstd,
        S::LibZlib,
        S::LibBrotli,
        S::LibProtobuf,
        S::LibTls,
        S::LibCryptography,
        S::LibStackTraces,
        S::PluginStatsd,
        S::PluginIdlejitter,
        S::PluginBash,
        S::ExportPrometheusExporter,
        S::ExportPrometheusRemoteWrite,
        S::ExportGraphite,
        S::ExportGraphiteHttp,
        S::ExportJson,
        S::ExportJsonHttp,
        S::ExportOpentsdb,
        S::ExportOpentsdbHttp,
        S::ExportAllmetrics,
        S::ExportShell,
    ]
};

/// The collectors in the daemon for one system.
const OF_SYSTEM: [(BuildSlot, &str); 10] = {
    use BuildSlot as S;
    [
        (S::PluginLinuxCgroups, "Linux"),
        (S::PluginLinuxProc, "Linux"),
        (S::PluginLinuxTc, "Linux"),
        (S::PluginLinuxDiskspace, "Linux"),
        (S::PluginTimex, "Linux"),
        (S::PluginFreebsd, "FreeBSD"),
        (S::PluginTimex, "FreeBSD"),
        (S::PluginMacos, "MacOS"),
        (S::PluginTimex, "MacOS"),
        (S::PluginWindows, "Windows"),
    ]
};

/// What the other systems do not mention, unlike C.
const ONLY_ON: [(BuildSlot, &str); 5] = {
    use BuildSlot as S;
    [
        (S::PluginFreebsd, "FreeBSD"),
        (S::PluginMacos, "MacOS"),
        (S::PluginMacosLogs, "MacOS"),
        (S::PluginWindows, "Windows"),
        (S::PluginWindowsEvents, "Windows"),
    ]
};

/// The plugins that are programs of their own, under the names of their files. A packaged build has each of them in a
/// package that may not be installed, so the plugins directories say what there is.
const PROGRAMS: [(BuildSlot, &str); 14] = {
    use BuildSlot as S;
    [
        (S::PluginApps, "apps.plugin"),
        (S::PluginLinuxCgroupNetwork, "cgroup-network"),
        (S::PluginDebugfs, "debugfs.plugin"),
        (S::PluginCups, "cups.plugin"),
        (S::PluginEbpf, "ebpf.plugin"),
        (S::PluginFreeipmi, "freeipmi.plugin"),
        (S::PluginNetworkViewer, "network-viewer.plugin"),
        (S::PluginSystemdJournal, "systemd-journal.plugin"),
        (S::PluginWindowsEvents, "windows-events.plugin"),
        (S::PluginMacosLogs, "macos-logs.plugin"),
        (S::PluginNfacct, "nfacct.plugin"),
        (S::PluginPerf, "perf.plugin"),
        (S::PluginSlabinfo, "slabinfo.plugin"),
        (S::PluginXen, "xenstat.plugin"),
    ]
};

/// The directories as configured. `lock` is the compiled-in `<varlib>/lock`, which C does not reconfigure.
#[derive(Clone, Debug, Default)]
pub struct Directories {
    pub user_config: String,
    pub stock_config: String,
    pub stock_data: String,
    pub cache: String,
    pub lib: String,
    pub plugins: String,
    pub web: String,
    pub log: String,
    pub lock: String,
    pub home: String,
}

/// What only the build of the binary knows.
#[derive(Clone, Debug, Default)]
pub struct BuildInputs {
    pub version: String,
    /// How the build was configured.
    pub configure: String,
    pub sqlite_version: String,
    pub directories: Directories,
}

/// The installer writes a few short lines.
const INSTALL_TYPE_FILE_MAX: u64 = 64 * 1024;

/// `.install-type` of the user configuration directory, written by the installer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallType {
    pub install_type: Option<String>,
    pub(crate) prebuilt_arch: Option<String>,
    pub(crate) prebuilt_dist: Option<String>,
}

impl InstallType {
    /// `get_install_type_internal()`: lines such as `INSTALL_TYPE='custom'`. Where there is one way to install, the file
    /// does not count.
    pub fn read(user_config_dir: &Path) -> Self {
        let mut found = Self::default();
        if let Some(only) = system::INSTALL_TYPE {
            found.install_type = Some(only.to_owned());
            return found;
        }
        let file = user_config_dir.join(".install-type");
        let Ok(text) = nd_files::read(&file, INSTALL_TYPE_FILE_MAX) else {
            return found;
        };
        for line in String::from_utf8_lossy(&text).lines() {
            let Some((name, value)) = line.trim().split_once('=') else {
                continue;
            };
            let slot = match name {
                "INSTALL_TYPE" => &mut found.install_type,
                "PREBUILT_ARCH" => &mut found.prebuilt_arch,
                "PREBUILT_DISTRO" => &mut found.prebuilt_dist,
                _ => continue,
            };
            *slot = Some(value.trim_matches('\'').to_string());
        }
        found
    }
}

impl SystemInfo {
    /// `get_install_type()`.
    pub fn set_install_type(&mut self, found: &InstallType) {
        for (field, value) in [
            (SystemField::InstallType, &found.install_type),
            (SystemField::PrebuiltArch, &found.prebuilt_arch),
            (SystemField::PrebuiltDist, &found.prebuilt_dist),
        ] {
            if let Some(value) = value {
                self.set(field, Some(value));
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemMemory {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

/// What is known once the configuration is read.
#[derive(Clone, Debug, Default)]
pub struct Runtime {
    /// The names of the configuration profile, separated by spaces.
    pub profile: String,
    pub stream_parent: bool,
    pub stream_child: bool,
    pub memory: Option<SystemMemory>,
}

#[derive(Clone, Debug, Default)]
struct Value {
    enabled: bool,
    text: Option<String>,
}

#[derive(Clone, Debug)]
pub struct BuildInfo {
    values: [Value; TABLE.len()],
}

/// The fields the system information overrides, which show as empty when unknown.
fn system_value(slot: BuildSlot, info: &SystemInfo) -> Option<&str> {
    use BuildSlot as S;
    use SystemField as F;

    let field = match slot {
        S::OsKernelName => F::KernelName,
        S::OsKernelVersion => F::KernelVersion,
        S::OsName => F::HostOsName,
        S::OsId => F::HostOsId,
        S::OsIdLike => F::HostOsIdLike,
        S::OsVersion => F::HostOsVersion,
        S::OsVersionId => F::HostOsVersionId,
        S::OsDetection => F::HostOsDetection,
        S::HwCpuCores => F::HostCores,
        S::HwCpuFrequency => F::HostCpuFreq,
        S::HwRamSize => F::HostRamTotal,
        S::HwDiskSpace => F::HostDiskSpace,
        S::HwArchitecture => F::Architecture,
        S::HwVirtualization => F::Virtualization,
        S::HwVirtualizationDetection => F::VirtDetection,
        S::ContainerName => F::Container,
        S::ContainerDetection => F::ContainerDetection,
        S::ContainerOsName => F::ContainerOsName,
        S::ContainerOsId => F::ContainerOsId,
        S::ContainerOsIdLike => F::ContainerOsIdLike,
        S::ContainerOsVersion => F::ContainerOsVersion,
        S::ContainerOsVersionId => F::ContainerOsVersionId,
        S::ContainerOsDetection => F::ContainerOsDetection,
        S::ContainerOrchestrator => {
            return Some(match info.get(F::IsK8sNode) {
                Some("true") => "kubernetes",
                _ => "none",
            });
        }
        _ => return None,
    };
    Some(info.get(field).unwrap_or(""))
}

impl BuildInfo {
    /// The build without the plugins that run as processes of their own, and before [`BuildInfo::set_runtime`].
    pub fn new(inputs: BuildInputs) -> Self {
        use BuildSlot as S;

        let mut info = Self {
            values: std::array::from_fn(|_| Value::default()),
        };
        for &slot in BUILT_IN {
            info.set_enabled(slot, true);
        }
        for (slot, system) in OF_SYSTEM {
            if system == nd_sys::BUILT_FOR {
                info.set_enabled(slot, true);
            }
        }
        for entry in &TABLE {
            if matches!(
                entry.category,
                Category::Packaging
                    | Category::OperatingSystem
                    | Category::Hardware
                    | Category::Container
            ) {
                info.set_text(entry.slot, "unknown");
            }
        }

        let directories = inputs.directories;
        for (slot, text) in [
            (S::PackagingNetdataVersion, inputs.version),
            (S::PackagingConfigureOptions, inputs.configure),
            (S::DbSqlite, inputs.sqlite_version),
            (S::DirUserConfig, directories.user_config),
            (S::DirStockConfig, directories.stock_config),
            (S::DirStockData, directories.stock_data),
            (S::DirCache, directories.cache),
            (S::DirLib, directories.lib),
            (S::DirPlugins, directories.plugins),
            (S::DirWeb, directories.web),
            (S::DirLog, directories.log),
            (S::DirLock, directories.lock),
            (S::DirHome, directories.home),
            (S::FeatureBuiltFor, nd_sys::BUILT_FOR.into()),
            (
                S::FeatureStreamingCompression,
                "zstd lz4 gzip brotli".into(),
            ),
            (S::FeatureTiering, nd_base::STORAGE_TIERS.to_string()),
            (S::FeatureAllocator, "system".into()),
            (S::DbDbengine, "zstd lz4".into()),
            (S::LibProtobuf, "bundled".into()),
        ] {
            info.set_text(slot, text);
        }
        info
    }

    /// Which plugin programs are in any of these directories.
    pub fn set_installed_plugins<'a>(
        &mut self,
        directories: impl Iterator<Item = &'a Path> + Clone,
    ) {
        for (slot, file) in PROGRAMS {
            let file = format!("{file}{EXE_SUFFIX}");
            let is_there = directories.clone().any(|dir| dir.join(&file).is_file());
            self.set_enabled(slot, is_there);
        }
    }

    /// For what the packaging decides, such as the external plugins it installs.
    pub fn set_enabled(&mut self, slot: BuildSlot, enabled: bool) {
        self.values[slot as usize].enabled = enabled;
    }

    pub fn set_text(&mut self, slot: BuildSlot, text: impl Into<String>) {
        self.values[slot as usize].text = Some(text.into());
    }

    pub fn set_install_type(&mut self, found: &InstallType) {
        for (slot, value) in [
            (BuildSlot::PackagingInstallType, &found.install_type),
            (BuildSlot::PackagingArchitecture, &found.prebuilt_arch),
            (BuildSlot::PackagingDistro, &found.prebuilt_dist),
        ] {
            self.set_text(slot, value.as_deref().unwrap_or("unknown"));
        }
    }

    pub fn set_runtime(&mut self, runtime: &Runtime) {
        use BuildSlot as S;

        self.set_text(S::RuntimeProfile, runtime.profile.as_str());
        self.set_enabled(S::RuntimeParent, runtime.stream_parent);
        self.set_enabled(S::RuntimeChild, runtime.stream_child);
        if let Some(memory) = runtime.memory {
            self.set_text(S::RuntimeMemTotal, memory.total_bytes.to_string());
            self.set_text(S::RuntimeMemAvail, memory.available_bytes.to_string());
        }
    }

    fn entries(&self, category: Category) -> impl Iterator<Item = (&Entry, &Value)> {
        let is_known = |entry: &Entry| {
            ONLY_ON
                .iter()
                .all(|(slot, system)| entry.slot != *slot || *system == nd_sys::BUILT_FOR)
        };
        TABLE
            .iter()
            .zip(&self.values)
            .filter(move |(entry, _)| entry.category == category && is_known(entry))
    }

    /// `print_build_info()`: the text of `-W buildinfo`.
    pub fn to_console(&self, system: &SystemInfo) -> String {
        let mut out = String::new();
        for (category, _, title) in CATEGORIES {
            out.push_str(title);
            out.push_str(":\n");
            for (entry, value) in self.entries(category) {
                let text = system_value(entry.slot, system).or(value.text.as_deref());
                let padding = "_".repeat(59usize.saturating_sub(entry.print.len()));
                out.push_str(&format!("    {} {padding} : ", entry.print));
                if entry.text {
                    out.push_str(text.unwrap_or("unknown"));
                } else {
                    out.push_str(if value.enabled { "YES" } else { "NO" });
                    if let Some(text) = text {
                        out.push_str(&format!(" ({text})"));
                    }
                }
                out.push('\n');
            }
        }
        out
    }

    /// `build_info_to_json_object()`: one object for each category, in the object the writer is in.
    pub fn to_json(&self, w: &mut JsonWriter, system: &SystemInfo) {
        for (category, key, _) in CATEGORIES {
            w.member_add_object(key);
            for (entry, value) in self.entries(category) {
                match system_value(entry.slot, system).or(value.text.as_deref()) {
                    Some(text) => w.member_add_string(entry.json, text),
                    None => w.member_add_boolean(entry.json, value.enabled),
                }
            }
            w.object_close();
        }
    }

    /// The document of `-W buildinfojson`, which C prints with one more newline after it.
    pub fn to_json_document(&self, system: &SystemInfo) -> Vec<u8> {
        let mut w = JsonWriter::new(JsonOptions::default());
        self.to_json(&mut w, system);
        w.finalize()
    }

    /// `build_info_features()`: the `buildinfo` text of `/api/v1/info`.
    pub fn features(&self) -> String {
        TABLE
            .iter()
            .zip(&self.values)
            .filter(|(_, value)| value.enabled)
            .filter_map(|(entry, _)| entry.feature)
            .collect::<Vec<_>>()
            .join("|")
    }
}

#[cfg(test)]
mod tests;
