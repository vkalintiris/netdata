// SPDX-License-Identifier: GPL-3.0-or-later
//! `claim.conf`: its text, its place and how it is written.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const DEFAULT_URL: &str = "https://app.netdata.cloud";

pub struct Settings {
    pub url: String,
    pub token: String,
    pub rooms: String,
    pub proxy: String,
    pub insecure: bool,
}

impl Settings {
    pub fn file_text(&self) -> String {
        // an empty option is left commented out: an empty proxy would not mean what an absent one does
        let option = |name: &str, value: &str| match value {
            "" => format!("#    {name} = "),
            _ => format!("{name} = {value}"),
        };
        let url = match self.url.as_str() {
            "" => DEFAULT_URL,
            url => url,
        };
        format!(
            "[global]\n    url = {url}\n    token = {}\n    {}\n    {}\n    insecure = {}\n",
            self.token,
            option("rooms", &self.rooms),
            option("proxy", &self.proxy),
            if self.insecure { "yes" } else { "no" },
        )
    }
}

/// `etc\netdata\claim.conf` under the current directory, or under the installation when the current
/// directory is its `usr\bin`.
pub fn default_path(current_dir: &Path) -> PathBuf {
    let is_named = |path: &Path, name: &str| {
        path.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    };
    let base = match current_dir.parent() {
        Some(usr) if is_named(current_dir, "bin") && is_named(usr, "usr") => {
            usr.parent().unwrap_or(usr)
        }
        _ => current_dir,
    };
    base.join("etc").join("netdata").join("claim.conf")
}

/// Writes a new file beside `path` and renames it over, so that there is never half a file.
pub fn replace(
    path: &Path,
    text: &str,
    create: impl FnOnce(&Path) -> io::Result<File>,
) -> io::Result<()> {
    if path.file_name().is_none() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(temporary);
    // left by a run that was killed and had the same process id
    let _ = fs::remove_file(&temporary);

    let mut file = create(&temporary)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    written
        .and_then(|()| fs::rename(&temporary, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
}
