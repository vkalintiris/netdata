// SPDX-License-Identifier: GPL-3.0-or-later
//! What `netdata -W ...` does instead of running the daemon. Each returns the exit code.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use flate2::read::MultiGzDecoder;
use nd_config::linux::LinuxHost;
use nd_config::sections::directories::Directories as Dirs;
use nd_config::sections::{global as host_options, logs};
use nd_config::{Config, Facts};
use nd_sqlite::Location;
use nd_system_info::{
    BuildInfo, BuildInputs, BuildSlot, Directories, InstallType, Runtime, SystemInfo, SystemMemory,
};
use nd_text::pattern::Separators;
use nd_text::{PatternMatch, PrefixMode, SimplePattern};

use crate::cmdline::CommandLine;
use crate::{built, privileges, settings};

/// The value of an option of netdata.conf, or of cloud.conf when `file` is `cloud`, after the sections with calculated
/// defaults were read.
pub fn get(line: CommandLine, file: &str, section: &str, name: &str, default: &str) -> String {
    let cloud = line.cloud.clone();
    let (config, facts, startup) = line.loaded();
    let facts = settings::stream::with_stream_role(facts, &startup.directories);
    logs::load(&config, &facts, &startup.directories.log);
    settings::cloud::license_manager_only(&config);
    let profile = settings::global::detect(&config, &facts);
    host_options::host(&config, &facts, &LinuxHost);
    settings::global::malloc(&config, &facts, profile);
    settings::db::load(&config, &profile.defaults());
    if file == "cloud" {
        settings::cloud::load_cloud(&cloud, &startup.directories);
        return cloud.get(section, name, default);
    }
    config.get(section, name, default)
}

fn unpack(file: &Path, to: &mut impl Write) -> io::Result<()> {
    io::copy(&mut MultiGzDecoder::new(File::open(file)?), to).map(drop)
}

/// Prints the CMake cache of the build, which packages have beside the stock data.
pub fn cmake_cache() -> u8 {
    let file = Path::new(built::STOCK_DATA_DIR).join("build-info-cmake-cache.gz");
    if let Err(e) = unpack(&file, &mut io::stdout().lock()) {
        println!(
            "Could not open build info cmake cache archive located at {}: {e}",
            file.display()
        );
        println!("Configured with: {}", built::CONFIGURE);
    }
    0
}

pub fn simple_pattern(pattern: &str, text: &str) -> u8 {
    let compiled = SimplePattern::new(pattern, Separators::Whitespace, PrefixMode::Exact, true);
    let mut wildcarded = Vec::new();
    let result = compiled.check_extract(text, &mut wildcarded, text.len() + 1);
    let wildcarded = String::from_utf8_lossy(&wildcarded);
    let (verdict, verb, code) = match result {
        PatternMatch::Positive => ("POSITIVE MATCHED", "matches", 0),
        PatternMatch::Negative => ("NEGATIVE MATCHED", "matches", 0),
        PatternMatch::NotMatched => ("NOT MATCHED", "does not match", 1),
    };
    println!("RESULT: {verdict} - pattern '{pattern}' {verb} '{text}', wildcarded '{wildcarded}'");
    code
}

/// The libraries that are linked. `build.rs` finds the versions, when the sources have the `Cargo.lock`.
fn libraries() -> [(BuildSlot, String); 7] {
    let named = |name: &str, version: Option<&str>| match version {
        Some(version) => format!("{name} {version}"),
        None => name.to_owned(),
    };
    let ring = named("ring", option_env!("NETDATA_LIB_RING"));
    let aws = named("aws-lc-rs", option_env!("NETDATA_LIB_AWS_LC_RS"));
    [
        (
            BuildSlot::LibLz4,
            named("lz4_flex", option_env!("NETDATA_LIB_LZ4_FLEX")),
        ),
        (
            BuildSlot::LibZstd,
            named("zstd", option_env!("NETDATA_LIB_ZSTD")),
        ),
        (
            BuildSlot::LibZlib,
            named("flate2", option_env!("NETDATA_LIB_FLATE2")),
        ),
        (
            BuildSlot::LibBrotli,
            named("brotli", option_env!("NETDATA_LIB_BROTLI")),
        ),
        (
            BuildSlot::LibProtobuf,
            named("prost", option_env!("NETDATA_LIB_PROST")),
        ),
        (
            BuildSlot::LibTls,
            named("rustls", option_env!("NETDATA_LIB_RUSTLS")),
        ),
        (BuildSlot::LibCryptography, format!("{ring}, {aws}")),
    ]
}

/// The build of this binary with the directories in use.
pub fn describe_build(config: &Config, facts: &Facts, dirs: &Dirs) -> BuildInfo {
    let text = |path: &Path| path.display().to_string();
    let lib = Path::new(built::LIB_DIR);
    let mut info = BuildInfo::new(BuildInputs {
        version: built::VERSION.to_owned(),
        configure: built::CONFIGURE.to_owned(),
        sqlite_version: nd_sqlite::rusqlite::version().to_owned(),
        directories: Directories {
            user_config: text(&dirs.config),
            stock_config: text(&dirs.stock_config),
            stock_data: text(&dirs.stock_data),
            cache: text(&dirs.cache),
            lib: text(&dirs.lib),
            plugins: dirs.plugins.first().map(|p| text(p)).unwrap_or_default(),
            web: text(&dirs.web),
            log: text(&dirs.log),
            lock: text(&lib.join("lock")),
            home: text(&settings::directories::home(config, lib)),
        },
    });
    info.set_enabled(BuildSlot::ExportMongoc, cfg!(feature = "mongodb"));
    for (slot, text) in libraries() {
        info.set_text(slot, text);
    }
    info.set_text(BuildSlot::LibStackTraces, "std::backtrace");
    info.set_enabled(BuildSlot::DeveloperMode, cfg!(debug_assertions));
    info.set_install_type(&InstallType::read(&dirs.config));
    info.set_installed_plugins(dirs.plugins.iter().map(|path| path.as_path()));
    info.set_runtime(&Runtime {
        profile: settings::global::detect(config, facts).name().to_owned(),
        stream_parent: facts.stream_parent,
        stream_child: facts.stream_child,
        memory: facts.memory.map(|m| SystemMemory {
            total_bytes: m.total,
            available_bytes: m.available,
        }),
    });
    info
}

pub fn build_info(line: CommandLine, json: bool) -> u8 {
    let (config, facts, startup) = line.loaded();
    let facts = settings::stream::with_stream_role(facts, &startup.directories);
    let info = describe_build(&config, &facts, &startup.directories);

    let mut system = SystemInfo::default();
    let script = startup
        .directories
        .plugins
        .first()
        .map(|p| p.join("system-info.sh"));
    if let Some(script) = script
        && let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        && let Err(e) = runtime.block_on(system.detect(&script))
    {
        tracing::warn!("Cannot detect the system with '{}': {e}", script.display());
    }
    if json {
        println!(
            "{}",
            String::from_utf8_lossy(&info.to_json_document(&system))
        );
    } else {
        print!("{}", info.to_console(&system));
    }
    0
}

pub enum Sqlite {
    Recover,
    Compact,
    Analyze,
    AlertCleanup,
}

/// Deletes the health log of charts that are not stored any more.
fn end_deleted_alerts(databases: &nd_sqlite::Config) -> Result<(), String> {
    let meta = nd_sqlite::open_meta(databases).map_err(|e| e.to_string())?;
    let conn = meta.lock().map_err(|e| e.to_string())?;
    if nd_health::end_deleted_charts(&conn) {
        Ok(())
    } else {
        Err("the stored hosts cannot be read".into())
    }
}

pub fn sqlite(line: CommandLine, what: Sqlite) -> u8 {
    let (config, facts, startup) = line.loaded();
    // the daemon must be able to use what is made here, and root is not to follow what is in a directory of its user
    let cache = startup.directories.cache;
    if let Err(e) = privileges::work_as(&host_options::run_as_user(&config, &facts), &cache) {
        tracing::error!("{e}");
        return 1;
    }
    let result = nd_sqlite::init_library()
        .map_err(|e| e.to_string())
        .and_then(|()| {
            let databases = nd_sqlite::Config::new(
                Location::Directory(cache.clone()),
                settings::sqlite::load(&config),
            );
            match what {
                Sqlite::Recover => {
                    nd_sqlite::recover_meta(&cache);
                    Ok(())
                }
                Sqlite::Compact => nd_sqlite::compact_meta(&databases).map_err(|e| e.to_string()),
                Sqlite::Analyze => nd_sqlite::analyze_meta(&databases).map_err(|e| e.to_string()),
                Sqlite::AlertCleanup => end_deleted_alerts(&databases),
            }
        });
    match result {
        Ok(()) => 0,
        Err(e) => {
            tracing::error!("The maintenance of the metadata database failed: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cmake_cache_is_unpacked() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cache.gz");
        let packed = File::create(&file).unwrap();
        let mut packed = flate2::write::GzEncoder::new(packed, flate2::Compression::default());
        packed.write_all(b"ENABLE_ML:BOOL=ON\n").unwrap();
        packed.finish().unwrap();
        let mut shown = Vec::new();
        unpack(&file, &mut shown).unwrap();
        assert_eq!(shown, b"ENABLE_ML:BOOL=ON\n");
        assert!(unpack(&dir.path().join("none.gz"), &mut shown).is_err());
    }

    #[test]
    fn the_linked_libraries_have_versions() {
        for (slot, text) in libraries() {
            let numbers = text
                .split(' ')
                .filter(|word| word.starts_with(|c: char| c.is_ascii_digit()));
            assert!(numbers.count() >= 1, "{slot:?}: {text}");
        }
    }
}
