// SPDX-License-Identifier: GPL-3.0-or-later

//! What administrators decided for the earlier installation, in its files and around it.
//!
//! The user of the Agent may own `/etc/netdata`, so its files are read like those of the state: see [`Dir`].

use super::dir::{Dir, Kind, printable, shown};
use super::netdata_conf::{Origin, has_old_place, names_old_place, value, without_old_defaults};
use super::systemd::{Unit, output};
use super::{CONFIG, STATIC, copy::replace};
use crate::accounts;
use crate::commands::Failure;
use crate::files::{self, Places, own_directory, trusted};
use crate::launcher::Account;
use crate::say;
use crate::setup::account;
use std::ffi::CStr;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Failure>;

const NETDATA_CONF: &CStr = c"netdata.conf";
const UPDATER: &str = "/usr/libexec/netdata/netdata-updater.sh";
/// More than any configuration needs.
const MAX_SIZE: u64 = 1 << 20;
/// Who has more of them has understood after these.
const MAX_REPORTED: usize = 20;
const MAX_DEPTH: usize = 16;

/// A file of the administrator.
struct Conf {
    data: Vec<u8>,
    /// Nobody but root can change it.
    is_trusted: bool,
    /// It is a link to somewhere else.
    is_link: bool,
}

/// None if there is none that can be read, which then does not matter to the new Agent either.
fn read_conf(directory: &Path) -> std::result::Result<Option<Conf>, String> {
    match directory.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        _ => {}
    }
    let dir = Dir::open(directory)?;
    let path = directory.join("netdata.conf");
    let error = |e: io::Error| format!("{}: {e}", path.display());
    let entry = dir.entry(NETDATA_CONF).map_err(error)?;
    match entry.map(|entry| entry.kind) {
        None => Ok(None),
        Some(Kind::Link) => Ok(files::read(&trusted(&path)?)?.map(|data| Conf {
            data,
            is_trusted: true,
            is_link: true,
        })),
        Some(_) => {
            let file = dir.read(NETDATA_CONF).map_err(error)?;
            let is_private = |file: &fs::File| {
                let meta = file.metadata().map_err(error)?;
                Ok::<_, String>(meta.uid() == 0 && meta.mode() & 0o022 == 0)
            };
            let is_trusted = is_private(&dir.0)? && is_private(&file)?;
            let mut data = Vec::new();
            let mut file = file.take(MAX_SIZE + 1);
            file.read_to_end(&mut data).map_err(error)?;
            if data.len() as u64 > MAX_SIZE {
                return Err(format!("{} is too large", path.display()));
            }
            Ok(Some(Conf {
                data,
                is_trusted,
                is_link: false,
            }))
        }
    }
}

fn directory(origin: Origin) -> PathBuf {
    match origin {
        Origin::Package => CONFIG.into(),
        Origin::Static => Path::new(STATIC).join(CONFIG.trim_start_matches('/')),
    }
}

/// Makes sure that the new Agent can read them. The service does it too, but then the earlier Agent is gone. `is_copied`
/// says that those of a static installation are in the usual place already.
pub fn settle(
    origin: Origin,
    is_copied: bool,
    unit: Option<&Unit>,
    account: &Account,
) -> Result<()> {
    let directory = match is_copied {
        true => CONFIG.into(),
        false => directory(origin),
    };
    let arguments = unit.map(Unit::arguments).unwrap_or_default();
    crate::settings::settle_in(&directory, &arguments, account).map_err(|e| {
        Failure::refused(format!(
            "nothing was stopped, because the new Agent would not work with the settings: {e}"
        ))
    })
}

/// The user of the earlier Agent, and where that was said. None if it was the one that nd-manager uses anyway.
pub fn user(origin: Origin, unit: Option<&Unit>) -> Result<Option<(String, String)>> {
    let of_unit = unit.and_then(Unit::user);
    let found = match of_unit {
        Some(user) => Some((user.to_owned(), "'User=' of netdata.service".to_owned())),
        None => {
            let directory = directory(origin);
            let path = directory.join("netdata.conf");
            let conf = read_conf(&directory).map_err(Failure::refused)?;
            let user = conf.and_then(|conf| {
                let user = value(&conf.data, "global", "run as user")?;
                Some((user, conf.is_trusted))
            });
            match user {
                // Whoever has the user of the Agent could become another one.
                Some((user, false)) if user != crate::run::USER => {
                    return Err(Failure::refused(format!(
                        "{} says that the Agent runs as '{}', and users other than root can change that file. If it is right, write 'user: NAME' to /etc/netdata-manager/config.yaml, then run 'nd-manager migrate'",
                        path.display(),
                        printable(user.as_bytes())
                    )));
                }
                user => {
                    user.map(|(user, _)| (user, format!("'run as user' in {}", path.display())))
                }
            }
        }
    };
    Ok(found.filter(|(user, _)| user != crate::run::USER))
}

/// Whether a daily job updates the packages, and how that is started.
fn updates() -> std::result::Result<Option<String>, String> {
    let text = output(UPDATER, &["--auto-update-status"])?;
    let kind = text
        .rsplit_once(" are on (")
        .and_then(|(_, kind)| kind.trim().strip_suffix(')'));
    Ok(kind.map(str::to_owned))
}

/// The job of a static installation would install that again.
pub fn take_over_job() -> std::result::Result<(), String> {
    let Some(kind) = updates()? else {
        return Ok(());
    };
    output(UPDATER, &["--enable-auto-updates", &kind])?;
    say!("The daily job for updates ({kind}) now updates the package 'netdata'");
    Ok(())
}

/// Only if there is none: whoever wrote one has decided.
pub fn write_configuration(places: &Places, user: Option<&(String, String)>) -> Result<()> {
    let path = places.configuration();
    if path.symlink_metadata().is_ok() {
        return Ok(());
    }
    let (value, reason) = match updates().map_err(Failure::failed)? {
        Some(kind) => (
            "true",
            format!("Automatic updates of the earlier installation were on ({kind})."),
        ),
        None => (
            "package",
            "Automatic updates of the earlier installation were off: the Agent gets the version of the package 'netdata'."
                .to_owned(),
        ),
    };
    let mut text = format!(
        "# Written by 'nd-manager migrate' from the settings of the earlier installation. Change it as you like.\n\n\
        # {reason}\nupdates: {value}\n"
    );
    if let Some((user, reason)) = user {
        // JSON is YAML too, and has a way to write each name.
        let quoted = serde_json::Value::from(user.as_str());
        text += &format!("# This was {reason}.\nuser: {quoted}\n");
    }
    own_directory(&places.config).map_err(Failure::failed)?;
    files::write(&path, text.as_bytes())
        .map_err(|e| Failure::failed(format!("{}: {e}", path.display())))?;
    say!("Wrote 'updates: {value}' to {}: {reason}", path.display());
    if let Some((user, reason)) = user {
        say!(
            "Wrote 'user: {user}' to {}: this was {reason}",
            path.display()
        );
    }
    Ok(())
}

/// Removes settings from the configuration of the new Agent that name directories which are gone.
pub fn correct_netdata_conf(origin: Origin) -> std::result::Result<(), String> {
    let path = Path::new(CONFIG).join("netdata.conf");
    let shown = path.display();
    let Some(conf) = read_conf(Path::new(CONFIG))? else {
        return Ok(());
    };
    let edited = without_old_defaults(&conf.data, origin);
    for option in edited.reported {
        say!("Look at '{option}' in {shown}: it names a place of the earlier installation");
    }
    if edited.removed.is_empty() {
        return Ok(());
    }
    if conf.is_link {
        for option in edited.removed {
            say!(
                "Remove '{option}' from {shown}: this directory has moved. Not done here, because the file is a link"
            );
        }
        return Ok(());
    }
    let error = |e: io::Error| format!("{shown}: {e}");
    let dir = Dir::open(Path::new(CONFIG))?;
    let copy = dir
        .free_name(NETDATA_CONF, ".before-nd-manager")
        .map_err(error)?;
    let original = dir.read(NETDATA_CONF).map_err(error)?;
    replace(&dir, &copy, &conf.data, &original).map_err(error)?;
    replace(&dir, NETDATA_CONF, &edited.data, &original).map_err(error)?;
    for option in edited.removed {
        say!(
            "Made a comment of '{option}' in {shown}: it was the default, and the directory has moved"
        );
    }
    say!(
        "The file as it was is '{CONFIG}/{}'",
        printable(copy.to_bytes())
    );
    Ok(())
}

/// Names the files of the administrator that have paths of the earlier installation. What these mean, nobody else knows.
/// Returns whether there are any, with `netdata.conf`, for which [`correct_netdata_conf`] has named the options.
pub fn report_paths() -> bool {
    let mut found = Vec::new();
    let conf = read_conf(Path::new(CONFIG)).ok().flatten();
    let is_in_conf = conf.is_some_and(|conf| has_old_place(&conf.data));
    if let Ok(dir) = Dir::open(Path::new(CONFIG)) {
        search(&dir, Path::new(CONFIG), 0, &mut found);
    }
    if let Ok(dir) = Dir::open(Path::new("/etc/logrotate.d")) {
        search_file(
            &dir,
            c"netdata",
            Path::new("/etc/logrotate.d/netdata"),
            &mut found,
        );
    }
    let is_found = is_in_conf || !found.is_empty();
    let more = found.len() > MAX_REPORTED;
    for place in found.into_iter().take(MAX_REPORTED) {
        say!("Look at {place}: it has a path of the earlier installation");
    }
    if more {
        say!(
            "There are more files with such paths: grep -rE '/opt/netdata|/usr/libexec/netdata' {CONFIG}"
        );
    }
    is_found
}

fn search(dir: &Dir, path: &Path, depth: usize, found: &mut Vec<String>) {
    use std::os::unix::ffi::OsStrExt;
    for name in dir.names().unwrap_or_default() {
        if found.len() > MAX_REPORTED {
            return;
        }
        // The file of the package names both places, and the others are not in use.
        let bytes = name.to_bytes();
        if depth == 0 && matches!(bytes, b"edit-config" | b"netdata.conf")
            || [&b".before-"[..], b".rpmsave", b".rpmnew", b".dpkg-"]
                .iter()
                .any(|part| bytes.windows(part.len()).any(|window| window == *part))
        {
            continue;
        }
        let path = path.join(std::ffi::OsStr::from_bytes(bytes));
        match dir.entry(&name).ok().flatten().map(|entry| entry.kind) {
            Some(Kind::Directory) if depth < MAX_DEPTH => {
                if let Ok(below) = dir.sub(&name) {
                    search(&below, &path, depth + 1, found);
                }
            }
            Some(Kind::File) => search_file(dir, &name, &path, found),
            _ => {}
        }
    }
}

fn search_file(dir: &Dir, name: &CStr, path: &Path, found: &mut Vec<String>) {
    let mut data = Vec::new();
    let read = dir
        .read(name)
        .and_then(|file| file.take(MAX_SIZE).read_to_end(&mut data));
    if read.is_err() {
        return;
    }
    let mut lines = data.split(|b| *b == b'\n').enumerate();
    let line =
        lines.find(|(_, line)| !line.trim_ascii().starts_with(b"#") && names_old_place(line));
    if let Some((number, _)) = line {
        found.push(format!("{}:{}", shown(path), number + 1));
    }
}

/// The account of the Agent, as the service will use it.
pub fn agent(places: &Places, user: Option<&(String, String)>) -> Result<crate::launcher::Account> {
    let configured = match places.configuration().symlink_metadata() {
        Ok(_) => {
            crate::configuration::Configuration::load(&places.configuration())
                .map_err(Failure::failed)?
                .user
        }
        Err(_) => user.map(|(user, _)| user.clone()),
    };
    let name = configured.unwrap_or_else(|| crate::run::USER.into());
    let failure = match accounts::user(&name) {
        // As root, the new Agent does not run at all.
        Ok(Some(_)) => Failure::refused,
        // The directory service that knows this user may not run yet.
        _ => Failure::failed,
    };
    account(&name).map(|(account, _)| account).map_err(failure)
}
