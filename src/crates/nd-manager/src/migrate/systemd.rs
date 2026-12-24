// SPDX-License-Identifier: GPL-3.0-or-later

//! The unit of the service, and what administrators changed in it for the earlier Agent.

use crate::files;
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SERVICE: &str = "netdata.service";
/// The package puts it there so that nobody restarts the earlier Agent.
const GUARD: &str = "/run/systemd/system/netdata.service.d/netdata-migrate.conf";
const DROP_INS: &str = "/etc/systemd/system/netdata.service.d";
const DROP_IN: &str = "zz-nd-manager.conf";
/// The unit of a static installation, from the scripts of the package. It takes the place of that of the package until the
/// state is copied, so the earlier Agent goes on over crashes and restarts of the system.
const KEPT: &str = "/etc/systemd/system/netdata.service";
/// Its first words. Without them it is a file of the administrator, which nobody touches.
const KEPT_MARK: &[u8] = b"# Kept by the package of nd-manager";
const PROGRAM: &str = "/usr/sbin/nd-manager";
const OPTIONS: &str = "-P /run/netdata/netdata.pid -D";
/// The command of the package, which starts nd-manager for the options of the Agent.
const COMMANDS: [&str; 2] = ["/usr/sbin/netdata", "/sbin/netdata"];
/// What nd-manager cannot do without. Each program needs others, and runs with less if an administrator wants that.
const CAPABILITIES: [&str; 4] = ["cap_kill", "cap_setgid", "cap_setuid", "cap_setpcap"];
/// All that [`corrections`] looks at.
const PROPERTIES: [&str; 12] = [
    "ActiveState",
    "CapabilityBoundingSet",
    "DropInPaths",
    "ExecStart",
    "FragmentPath",
    "LoadState",
    "NeedDaemonReload",
    "ProtectSystem",
    "SubState",
    "Type",
    "UnitFileState",
    "User",
];

pub fn systemd_runs() -> bool {
    Path::new("/run/systemd/system").is_dir()
}

/// Runs a program of the system and returns what it prints.
pub fn output(program: &str, arguments: &[&str]) -> Result<String, String> {
    let command = format!("{program} {}", arguments.join(" "));
    let output = Command::new(program)
        .args(arguments)
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .env("SYSTEMD_COLORS", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{command}: {e}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(format!("{command}: {}, {}", output.status, error.trim()))
}

fn systemctl(arguments: &[&str]) -> Result<String, String> {
    output("systemctl", arguments)
}

pub fn stop() -> Result<(), String> {
    systemctl(&["stop", SERVICE]).map(drop)
}

/// Waits until nd-manager says that it is ready, or a program of before has started.
pub fn start() -> Result<(), String> {
    systemctl(&["start", SERVICE]).map(drop)
}

pub fn reload() -> Result<(), String> {
    systemctl(&["daemon-reload"]).map(drop)
}

pub fn read_kept() -> Result<Option<Vec<u8>>, String> {
    // A link is the way to mask a unit.
    if Path::new(KEPT).is_symlink() {
        return Ok(None);
    }
    let unit = files::read(Path::new(KEPT))?;
    Ok(unit.filter(|unit| unit.starts_with(KEPT_MARK)))
}

pub fn has_kept_unit() -> bool {
    read_kept().is_ok_and(|unit| unit.is_some())
}

/// Removes the kept unit, so that of the package counts after a reload.
pub fn remove_kept_unit() -> Result<(), String> {
    if read_kept()?.is_none() {
        return Ok(());
    }
    fs::remove_file(KEPT).map_err(|e| format!("{KEPT}: {e}"))?;
    // It must not come back after a loss of power, when nothing says any more that there is something to do.
    let directory = Path::new(KEPT).parent().expect("it is in a directory");
    if let Err(e) = fs::File::open(directory).and_then(|directory| directory.sync_all()) {
        crate::say!("cannot make sure that {KEPT} stays deleted: {e}");
    }
    Ok(())
}

pub fn put_unit_back(unit: &[u8]) -> Result<(), String> {
    files::write(Path::new(KEPT), unit).map_err(|e| format!("{KEPT}: {e}"))
}

pub fn has_guard() -> bool {
    Path::new(GUARD).exists()
}

/// Lets administrators start the service again. In this order: before the reload, systemd 239 would apply the watchdog of
/// the new unit to the earlier Agent, and kill it, so that one must have stopped.
pub fn remove_guard() -> Result<(), String> {
    match fs::remove_file(GUARD) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{GUARD}: {e}")),
        _ => {}
    }
    // Others may have put something there.
    let _ = fs::remove_dir(Path::new(GUARD).parent().expect("it is in a directory"));
    reload()
}

pub struct Unit(BTreeMap<String, String>);

impl Unit {
    pub fn load() -> Result<Self, String> {
        let property = format!("--property={}", PROPERTIES.join(","));
        let show = || systemctl(&["show", SERVICE, &property]).map(|text| Self::parse(&text));
        let unit = show()?;
        if unit.get("NeedDaemonReload") != "yes" {
            return Ok(unit);
        }
        systemctl(&["daemon-reload"])?;
        show()
    }

    /// As systemd has it now, for a program that systemd starts for this unit.
    pub fn loaded() -> Result<Self, String> {
        systemctl(&["show", SERVICE, "--property=ExecStart"]).map(|text| Self::parse(&text))
    }

    fn parse(text: &str) -> Self {
        let lines = text.lines().filter_map(|line| line.split_once('='));
        Unit(lines.map(|(n, v)| (n.to_owned(), v.to_owned())).collect())
    }

    fn get(&self, name: &str) -> &str {
        self.0.get(name).map_or("", String::as_str)
    }

    /// Also if it waits for its next start.
    pub fn is_active(&self) -> bool {
        let state = self.get("ActiveState");
        matches!(state, "active" | "activating" | "reloading")
    }

    /// Its last start failed or its program ended, and systemd starts it again after a pause.
    pub fn waits_for_restart(&self) -> bool {
        self.get("SubState").starts_with("auto-restart")
    }

    pub fn is_masked(&self) -> bool {
        self.get("UnitFileState").starts_with("masked") || self.get("LoadState") == "masked"
    }

    pub fn is_enabled(&self) -> bool {
        self.get("UnitFileState").starts_with("enabled")
    }

    /// It did not end because somebody stopped it.
    pub fn has_failed(&self) -> bool {
        self.get("ActiveState") == "failed"
    }

    /// Whether it starts the Agent of a static installation.
    pub fn is_static(&self) -> bool {
        let command = self.get("ExecStart");
        self.get("LoadState") == "loaded"
            && command.contains(&format!("{}/", super::STATIC))
            && !command.contains("/nd-manager")
    }

    /// The user that the unit names, if that is not root.
    pub fn user(&self) -> Option<&str> {
        Some(self.get("User")).filter(|user| !matches!(*user, "" | "root" | "0"))
    }

    /// The settings that keep nd-manager from working, as lines for a drop-in file, with the reason.
    fn corrections(&self) -> Vec<(String, String)> {
        let mut corrections = Vec::new();
        if self.get("LoadState") != "loaded" {
            return corrections;
        }
        let mut correct = |lines: String, reason: String| corrections.push((lines, reason));
        if let Some(user) = self.user() {
            correct(
                "User=root".into(),
                format!(
                    "Was '{user}'. nd-manager starts as root, and runs the Agent as another user"
                ),
            );
        }
        if let Some(set) = self.0.get("CapabilityBoundingSet") {
            let has = |name: &str| set.split(' ').any(|c| c.eq_ignore_ascii_case(name));
            let missing: Vec<_> = CAPABILITIES.into_iter().filter(|name| !has(name)).collect();
            if !missing.is_empty() {
                correct(
                    format!("CapabilityBoundingSet={}", missing.join(" ").to_uppercase()),
                    "Were missing. nd-manager starts and stops programs of other users".into(),
                );
            }
        }
        if let kind @ ("forking" | "oneshot" | "dbus") = self.get("Type") {
            correct(
                "Type=notify\nNotifyAccess=main".into(),
                format!("Was '{kind}'. nd-manager tells when it is ready"),
            );
        }
        if self.get("ProtectSystem") == "strict" {
            let file = "ReadWritePaths=/var/lib/netdata-manager /run".to_owned();
            // It cannot be seen in the other properties.
            if !self.get("DropInPaths").contains("nd-manager.conf") {
                correct(
                    file,
                    "Were read-only because of ProtectSystem=strict. nd-manager keeps releases there".into(),
                );
            }
        }
        if let Some((program, options)) = self.other_program() {
            correct(
                format!("ExecStart=\nExecStart={PROGRAM} run {options}"),
                format!(
                    "Was '{program}'. Without nd-manager there are no privileged plugins and no updates"
                ),
            );
        }
        corrections
    }

    /// The program that the unit starts, and the line with its arguments.
    fn command(&self) -> Option<(&str, &str)> {
        let value = self.get("ExecStart");
        let between = |from: &str, to: &str| Some(value.split_once(from)?.1.split_once(to)?.0);
        Some((
            between("path=", " ;")?,
            between("argv[]=", " ; ignore_errors=")?,
        ))
    }

    /// The arguments of the Agent, or of nd-manager, which hands them on. A name with a space in it looks like two.
    pub fn arguments(&self) -> Vec<String> {
        let line = self.command().map_or("", |(_, line)| line);
        let is_program = |word: &&str| word.ends_with("/netdata") || word.ends_with("/nd-manager");
        let words = line.split(' ').skip_while(|word| !is_program(word)).skip(1);
        words.map(str::to_owned).collect()
    }

    /// The program of the unit if that does not lead to nd-manager, and the options that the Agent gets from now on.
    fn other_program(&self) -> Option<(String, String)> {
        let (program, line) = self.command()?;
        let leads_to_us = |word: &str| COMMANDS.contains(&word) || word.ends_with("/nd-manager");
        if line.split(' ').any(leads_to_us) || leads_to_us(program) {
            return None;
        }
        let options = line.split_once(' ').map_or("", |(_, options)| options);
        // systemd does not tell where words with spaces begin and end.
        let is_clear = !options.contains(['"', '\'', '\\', ';']);
        let is_agent = program.ends_with("/netdata");
        let options = if is_agent && is_clear && !options.is_empty() {
            // Its settings are in the usual place then.
            let settings = format!("{}{}/", super::STATIC, super::CONFIG);
            let options = options.replace(&settings, &format!("{}/", super::CONFIG));
            options.replace('%', "%%")
        } else {
            OPTIONS.to_owned()
        };
        Some((program.to_owned(), options))
    }

    /// The name of a file that comes after all others of the unit.
    fn last_drop_in(&self) -> PathBuf {
        let paths = self.get("DropInPaths").split(' ');
        let names: Vec<_> = paths
            .filter_map(|path| Path::new(path).file_name()?.to_str())
            .collect();
        let mut name = DROP_IN.to_owned();
        while names.iter().any(|other| *other >= name.as_str()) {
            name.insert(0, 'z');
        }
        Path::new(DROP_INS).join(name)
    }

    /// Whether another file takes the place of the unit of the package.
    pub fn other_file(&self) -> Option<&str> {
        Some(self.get("FragmentPath")).filter(|path| path.starts_with("/etc/"))
    }
}

/// Puts back the settings that nd-manager needs, and only those. The settings of the administrator stay as they are, and
/// `systemctl cat` shows both.
pub fn correct() -> Result<(), String> {
    let unit = Unit::load()?;
    let corrections = unit.corrections();
    if corrections.is_empty() {
        return Ok(());
    }
    let path = unit.last_drop_in();
    let mut text = "\
# Written by 'nd-manager migrate'. Settings that were made for the earlier Agent keep nd-manager from working. This file puts
# back only what it needs, and has to come last. To undo it, delete it and run 'systemctl daemon-reload'.
[Service]
"
    .to_owned();
    for (lines, reason) in &corrections {
        text += &format!("# {}\n{lines}\n", super::dir::printable(reason.as_bytes()));
    }
    let error = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut directory = DirBuilder::new();
    directory
        .recursive(true)
        .mode(0o755)
        .create(DROP_INS)
        .map_err(error)?;
    files::write(&path, text.as_bytes()).map_err(error)?;
    systemctl(&["daemon-reload"])?;
    for (lines, reason) in &corrections {
        let line = lines.lines().last().unwrap_or_default();
        crate::say!("Wrote '{line}' to {}: {reason}", path.display());
    }
    match &Unit::load()?.corrections()[..] {
        [] => Ok(()),
        [(lines, _), ..] => Err(format!(
            "{} does not change what 'systemctl cat {SERVICE}' says: nd-manager needs '{}'",
            path.display(),
            lines.lines().last().unwrap_or_default()
        )),
    }
}

/// Removes what [`correct`] wrote, which an earlier Agent could not work with.
pub fn undo_corrections() -> Result<(), String> {
    let Ok(entries) = fs::read_dir(DROP_INS) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().ends_with(DROP_IN) {
            let path = entry.path();
            fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    let _ = fs::remove_dir(DROP_INS);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "User=root\nLoadState=loaded\nType=notify\nProtectSystem=full\n\
        CapabilityBoundingSet=cap_chown cap_kill cap_setgid cap_setuid cap_setpcap\n\
        ExecStart={ path=/usr/sbin/nd-manager ; argv[]=/usr/sbin/nd-manager run -D ; ignore_errors=no ; pid=0 }\n";

    /// The unit of the package with other settings.
    fn lines(changes: &str) -> Vec<String> {
        let unit = Unit::parse(&format!("{GOOD}{changes}"));
        unit.corrections()
            .into_iter()
            .map(|(lines, _)| lines)
            .collect()
    }

    fn exec(line: &str) -> String {
        let program = line.split(' ').next().unwrap();
        format!("ExecStart={{ path={program} ; argv[]={line} ; ignore_errors=no ; pid=0 }}")
    }

    #[test]
    fn only_what_does_not_work_is_put_back() {
        for (changes, expected) in [
            ("", vec![]),
            ("User=", vec![]),
            ("User=0", vec![]),
            ("Type=simple", vec![]),
            ("LoadState=masked\nUser=nd", vec![]),
            ("User=nd", vec!["User=root"]),
            (
                "CapabilityBoundingSet=cap_kill cap_setgid",
                vec!["CapabilityBoundingSet=CAP_SETUID CAP_SETPCAP"],
            ),
            (
                "CapabilityBoundingSet=",
                vec!["CapabilityBoundingSet=CAP_KILL CAP_SETGID CAP_SETUID CAP_SETPCAP"],
            ),
            ("Type=forking", vec!["Type=notify\nNotifyAccess=main"]),
            (
                "ProtectSystem=strict",
                vec!["ReadWritePaths=/var/lib/netdata-manager /run"],
            ),
        ] {
            assert_eq!(lines(changes), expected, "{changes}");
        }
        for (line, expected) in [
            ("/usr/sbin/netdata -D -c /x", None),
            ("/usr/bin/numactl -N 0 /usr/sbin/netdata -D", None),
            (
                "/usr/local/bin/wrapper -x",
                Some("-P /run/netdata/netdata.pid -D"),
            ),
            (
                "/opt/netdata/usr/sbin/netdata -P /x -D -W a%b",
                Some("-P /x -D -W a%%b"),
            ),
            (
                "/opt/netdata/bin/netdata -D -c /opt/netdata/etc/netdata/x -s /opt/netdata",
                Some("-D -c /etc/netdata/x -s /opt/netdata"),
            ),
            (
                "/opt/netdata/bin/netdata",
                Some("-P /run/netdata/netdata.pid -D"),
            ),
            (
                "/opt/netdata/bin/netdata -W 'a b'",
                Some("-P /run/netdata/netdata.pid -D"),
            ),
        ] {
            let expected = expected
                .map(|options| format!("ExecStart=\nExecStart=/usr/sbin/nd-manager run {options}"));
            assert_eq!(lines(&exec(line)), Vec::from_iter(expected), "{line}");
        }
    }

    #[test]
    fn arguments_of_the_agent() {
        for (line, expected) in [
            ("/usr/sbin/nd-manager run -D -c /x", "run -D -c /x"),
            ("/usr/bin/ionice -c 3 /usr/sbin/netdata -D", "-D"),
            ("/opt/netdata/bin/netdata -c /a/netdata", "-c /a/netdata"),
            ("/usr/sbin/netdata", ""),
            ("/usr/local/bin/wrapper -c 3", ""),
        ] {
            let arguments = Unit::parse(&exec(line)).arguments();
            assert_eq!(arguments.join(" "), expected, "{line}");
        }
        assert!(Unit::parse("").arguments().is_empty());
    }

    #[test]
    fn the_file_comes_last() {
        for (paths, expected) in [
            ("", "zz-nd-manager.conf"),
            (
                "/etc/a/override.conf /run/b/zz-a.conf",
                "zz-nd-manager.conf",
            ),
            ("/etc/a/zz-nd-manager.conf", "zzz-nd-manager.conf"),
            ("/etc/a/zzzz.conf /etc/a/x.conf", "zzzzz-nd-manager.conf"),
        ] {
            let path = Unit::parse(&format!("DropInPaths={paths}")).last_drop_in();
            assert_eq!(path, Path::new(DROP_INS).join(expected), "{paths}");
        }
    }

    #[test]
    fn states_of_the_service() {
        let unit = |text: &str| Unit::parse(text);
        assert!(
            unit("ActiveState=activating").is_active() && !unit("ActiveState=failed").is_active()
        );
        assert!(unit("UnitFileState=enabled-runtime").is_enabled());
        for state in ["disabled", "masked", "masked-runtime", "static", ""] {
            assert!(
                !unit(&format!("UnitFileState={state}")).is_enabled(),
                "{state}"
            );
        }
        assert!(unit("ActiveState=failed").has_failed());
        for (command, expected) in [
            ("/opt/netdata/bin/netdata -D", true),
            ("/usr/bin/nice /opt/netdata/usr/sbin/netdata", true),
            ("/usr/sbin/netdata -D -c /opt/netdata.conf", false),
            ("/usr/sbin/nd-manager run -c /opt/netdata/x", false),
        ] {
            let unit = unit(&format!("LoadState=loaded\n{}", exec(command)));
            assert_eq!(unit.is_static(), expected, "{command}");
        }
        assert!(
            unit("LoadState=masked").is_masked()
                && unit("UnitFileState=masked-runtime").is_masked()
        );
    }
}
