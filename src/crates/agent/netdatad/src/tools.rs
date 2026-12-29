// SPDX-License-Identifier: GPL-3.0-or-later
//! What `netdata -W ...` does instead of running the daemon. Each returns the exit code.

use std::path::Path;

use nd_config::linux::LinuxHost;
use nd_config::sections::directories::Directories as Dirs;
use nd_config::sections::{db, global, logs, profile};
use nd_config::{Config, Facts};
use nd_sqlite::Location;
use nd_system_info::{
    BuildInfo, BuildInputs, Directories, InstallType, Runtime, SystemInfo, SystemMemory,
};
use nd_text::pattern::Separators;
use nd_text::{PatternMatch, PrefixMode, SimplePattern};

use crate::cmdline::CommandLine;
use crate::{built, settings};

/// The value of an option of netdata.conf, or of cloud.conf when `file` is `cloud`, after the sections with calculated
/// defaults were read.
pub fn get(line: CommandLine, file: &str, section: &str, name: &str, default: &str) -> String {
    let cloud = line.cloud.clone();
    let (config, facts, startup) = line.loaded();
    let facts = settings::with_stream_role(facts, &startup.directories);
    logs::load(&config, &facts, &startup.directories.log);
    let profile = profile::detect(&config, &facts).defaults();
    global::host(&config, &facts, &LinuxHost);
    global::malloc(&config, &facts, &profile);
    db::load(&config, &profile);
    if file == "cloud" {
        settings::load_cloud(&cloud, &startup.directories);
        return cloud.get(section, name, default);
    }
    config.get(section, name, default)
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
            home: text(&config.get_path("directories", "home", lib)),
        },
    });
    info.set_install_type(&InstallType::read(&dirs.config));
    info.set_installed_plugins(dirs.plugins.iter().map(|path| path.as_path()));
    info.set_runtime(&Runtime {
        profile: profile::detect(config, facts).name().to_owned(),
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
    let facts = settings::with_stream_role(facts, &startup.directories);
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
    let (config, _, startup) = line.loaded();
    let cache = startup.directories.cache;
    let result = nd_sqlite::init_library()
        .map_err(|e| e.to_string())
        .and_then(|()| {
            let databases = nd_sqlite::Config::new(
                Location::Directory(cache.clone()),
                settings::sqlite(&config),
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
