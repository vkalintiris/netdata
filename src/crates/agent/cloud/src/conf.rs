// SPDX-License-Identifier: GPL-3.0-or-later
//! `cloud.d/cloud.conf` and `cloud.d/claimed_id` (`cloud-conf.c`, `claim_id.c`).

use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use uuid::Uuid;

use crate::ini::{FILE_LIMIT, Ini};

pub const DEFAULT_URL: &str = "https://app.netdata.cloud";
const GLOBAL: &str = "global";

/// `cloud.conf`. Missing options have their defaults.
// no `Debug`: it holds the claiming token
#[derive(Clone, Default)]
pub(crate) struct CloudConf {
    ini: Ini,
    /// Why the file could not be read. The values are then not the user's: nothing may be sent
    /// to the URL among them.
    pub(crate) unreadable: Option<String>,
    /// There is no file, although there is a claim.
    pub(crate) is_missing: bool,
}

/// How the reason of an unreadable file starts.
pub(crate) const UNREADABLE: &str = "cannot read cloud.conf";

impl CloudConf {
    /// `machine_guid` and `hostname` are filled in when the file has none.
    pub(crate) fn load(dir: &Path, machine_guid: &str, hostname: &str) -> Self {
        let path = dir.join("cloud.conf");
        let mut unreadable = None;
        let mut is_missing = false;
        let mut ini = match Ini::load(&path) {
            Ok(Some(ini)) if ini != Ini::default() => ini,
            Ok(None) => {
                is_missing = claimed_id_of_file(dir).is_some();
                Ini::default()
            }
            Ok(Some(_)) => {
                // what was in it is lost, and the default URL would be a guess
                if claimed_id_of_file(dir).is_some() {
                    tracing::error!(
                        "CLAIM: '{}' is empty, but the Agent is claimed. It does not \
                         connect, because it cannot know to which Netdata Cloud it belongs. \
                         Restore the file, or claim the Agent again.",
                        path.display()
                    );
                    unreadable = Some(format!("{UNREADABLE}: it is empty"));
                }
                Ini::default()
            }
            Err(e) => {
                tracing::error!("CLAIM: cannot load cloud config '{}': {e}", path.display());
                unreadable = Some(format!("{UNREADABLE}: {e}"));
                Ini::default()
            }
        };
        // the name before `url`
        if let Some(url) = ini.remove(GLOBAL, "cloud base url")
            && ini.get(GLOBAL, "url").is_none()
        {
            ini.set(GLOBAL, "url", &url);
        }
        let mut conf = Self {
            ini,
            unreadable,
            is_missing,
        };
        for (name, value) in [("machine_guid", machine_guid), ("hostname", hostname)] {
            if conf.get(name).unwrap_or_default().is_empty() {
                conf.set(name, value);
            }
        }
        conf
    }

    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.ini.get(GLOBAL, name)
    }

    pub(crate) fn set(&mut self, name: &str, value: &str) {
        self.ini.set(GLOBAL, name, value);
    }

    pub(crate) fn url(&self) -> &str {
        self.get("url").unwrap_or(DEFAULT_URL)
    }

    pub(crate) fn proxy(&self) -> &str {
        self.get("proxy").unwrap_or("env")
    }

    pub(crate) fn insecure(&self) -> bool {
        self.get("insecure").is_some_and(boolean)
    }

    pub(crate) fn save(&self, dir: &Path) -> io::Result<()> {
        // it holds the claiming token
        write_private(&dir.join("cloud.conf"), self.ini.generate().as_bytes())
    }
}

/// `inicfg_test_boolean_value()`.
pub(crate) fn boolean(value: &str) -> bool {
    ["yes", "true", "on", "auto", "on demand"]
        .iter()
        .any(|v| value.eq_ignore_ascii_case(v))
}

/// Replaces the file in one step. Not readable by others.
pub(crate) fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = std::path::PathBuf::from(temp);
    // a leftover would keep its old mode
    let _ = std::fs::remove_file(&temp);
    let result = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(content)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// A claim id from `cloud.conf`, else from the `claimed_id` file.
pub(crate) fn claimed_id(conf: &CloudConf, dir: &Path) -> Option<Uuid> {
    if let Some(text) = conf.get("claimed_id").filter(|t| !t.is_empty())
        && let Some(id) = parse_claimed_id(text, "cloud.conf")
    {
        return Some(id);
    }
    claimed_id_of_file(dir)
}

fn claimed_id_of_file(dir: &Path) -> Option<Uuid> {
    let path = dir.join("claimed_id");
    let text = nd_files::read_text(&path, FILE_LIMIT).ok()?;
    parse_claimed_id(&text, &path.display().to_string())
}

fn parse_claimed_id(text: &str, source: &str) -> Option<Uuid> {
    let id = nd_text::uuid::parse(text.trim_end())
        .or_else(|| nd_text::uuid::parse_compact(text.trim_end()))
        .map(Uuid::from_bytes);
    if id.is_none() {
        tracing::error!(
            "CLAIM: claimed_id '{text}' (loaded from '{source}'), is not a valid UUID."
        );
    }
    id.filter(|id| !id.is_nil())
}
