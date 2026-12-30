// SPDX-License-Identifier: GPL-3.0-or-later
//! From the process that somebody started to the daemon: background, pid file, limits, scheduling, user.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, fchown, lchown};
use std::path::{Path, PathBuf};

use nd_config::Config;
use nd_config::sections::directories::Directories;
use nd_log::{Logger, fatal};
use nix::sys::resource::{Resource, getrlimit, setrlimit};
use nix::sys::stat::{Mode, umask};
use nix::unistd::{ForkResult, Gid, Uid, User, setgroups, setresgid, setresuid, setsid};

use crate::sys;

const GLOBAL: &str = "global";
const OOM_FILE: &str = "/proc/self/oom_score_adj";
/// The daemon needs more for the connections and files of even a small host.
const FEWEST_FILES: u64 = 1024;

/// Allows as many open files as the administrator permits.
pub fn raise_open_files() {
    let (soft, hard) = match getrlimit(Resource::RLIMIT_NOFILE) {
        Ok(limits) => limits,
        Err(e) => {
            tracing::error!("getrlimit(RLIMIT_NOFILE) failed: {e}");
            return;
        }
    };
    tracing::info!("resources control: allowed file descriptors: soft = {soft}, max = {hard}");
    let mut now = hard;
    if let Err(e) = setrlimit(Resource::RLIMIT_NOFILE, hard, hard) {
        tracing::error!("setrlimit(RLIMIT_NOFILE, {{ {hard}, {hard} }}) failed: {e}");
        now = soft;
    }
    if now < FEWEST_FILES {
        tracing::error!(
            "Number of open file descriptors allowed for this process is too low (RLIMIT_NOFILE={now})"
        );
    }
}

/// Goes to the background as a session leader's child, so that no terminal can become its controlling one. Only the
/// daemon returns. Needs a process with one thread.
pub fn detach(mut step: impl FnMut(&str)) {
    for (name, last) in [("fork1", false), ("fork2", true)] {
        step(name);
        match sys::fork() {
            Some(Ok(ForkResult::Parent { .. })) => sys::exit_now(0),
            Some(Ok(ForkResult::Child)) => {}
            Some(Err(e)) => fatal!("cannot fork: {e}"),
            None => fatal!("cannot fork: threads run already"),
        }
        if !last && let Err(e) = setsid() {
            fatal!("Cannot become session leader: {e}");
        }
    }
}

/// Writes the pid file. An error is logged only: nothing in the daemon reads it.
pub fn write_pid_file(path: &Path) -> Option<File> {
    let shown = path.display();
    let opened = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(path);
    let mut file = match opened {
        Ok(file) => file,
        Err(e) => {
            tracing::error!("Failed to open pidfile '{shown}': {e}");
            return None;
        }
    };
    if let Err(e) = writeln!(file, "{}", std::process::id()) {
        tracing::error!("Cannot write pidfile '{shown}': {e}");
    }
    Some(file)
}

/// New files are for the user and the group of the daemon only.
pub fn restrict_new_files() {
    umask(Mode::from_bits_truncate(0o007));
}

fn oom_score() -> Option<i64> {
    fs::read_to_string(OOM_FILE).ok()?.trim().parse().ok()
}

/// The leading number of a text, as C's `atoll()`.
fn leading_number(text: &str) -> i64 {
    let digits = text.trim_start_matches(['+', '-']);
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    let number: i64 = digits
        .get(..end)
        .and_then(|d| d.parse().ok())
        .unwrap_or_default();
    if text.starts_with('-') {
        -number
    } else {
        number
    }
}

/// The score `[global] OOM score` asks for: `Err` when it is no number.
fn wanted_oom_score(setting: &str) -> Result<i64, ()> {
    if !setting.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+') {
        return Err(());
    }
    let wanted = leading_number(setting);
    let fitted = wanted.clamp(-1000, 1000);
    if fitted != wanted {
        tracing::error!(
            "Wanted Out-Of-Memory (OOM) score {wanted} is too {}. Using {fitted}",
            if wanted < fitted { "small" } else { "big" }
        );
    }
    Ok(fitted)
}

/// `[global] OOM score`, with the default from systemd's `OOMScoreAdjust` or what the process has.
pub fn adjust_oom_score(config: &Config, environment: Option<&str>) {
    let Some(old) = oom_score() else {
        tracing::error!("Out-Of-Memory (OOM) score setting is not supported on this system.");
        return;
    };
    let current = old.to_string();
    let default = environment.filter(|v| !v.is_empty()).unwrap_or(&current);
    let setting = config.get(GLOBAL, "OOM score", default);
    if setting == "keep" {
        tracing::info!("Out-Of-Memory (OOM) kept as-is (running with {old})");
        return;
    }
    let Ok(wanted) = wanted_oom_score(&setting) else {
        tracing::info!(
            "Out-Of-Memory (OOM) score not changed due to non-numeric setting: '{setting}' (running with {old})"
        );
        return;
    };
    if wanted == old {
        tracing::info!("Out-Of-Memory (OOM) score is already set to the wanted value {old}");
        return;
    }
    if let Err(e) = fs::write(OOM_FILE, wanted.to_string()) {
        tracing::error!(
            "Failed to adjust my Out-Of-Memory (OOM) score to {wanted}: {e}. Running with {old}. (systemd systems \
             may change it via netdata.service)"
        );
        return;
    }
    match oom_score() {
        Some(now) if now == wanted => {
            tracing::info!("Adjusted my Out-Of-Memory (OOM) score from {old} to {wanted}.");
        }
        now => tracing::error!(
            "Adjusted my Out-Of-Memory (OOM) score from {old} to {wanted}, but it has been set to {}.",
            now.map_or_else(|| "an unknown value".to_owned(), |n| n.to_string())
        ),
    }
}

/// A policy of `[global] process scheduling policy`.
struct Policy {
    name: &'static str,
    id: i32,
    has_priority: bool,
    has_nice: bool,
}

const POLICIES: [Policy; 6] = [
    Policy {
        name: "batch",
        id: libc::SCHED_BATCH,
        has_priority: false,
        has_nice: true,
    },
    Policy {
        name: "other",
        id: libc::SCHED_OTHER,
        has_priority: false,
        has_nice: true,
    },
    Policy {
        name: "nice",
        id: libc::SCHED_OTHER,
        has_priority: false,
        has_nice: true,
    },
    Policy {
        name: "idle",
        id: libc::SCHED_IDLE,
        has_priority: false,
        has_nice: false,
    },
    Policy {
        name: "rr",
        id: libc::SCHED_RR,
        has_priority: true,
        has_nice: false,
    },
    Policy {
        name: "fifo",
        id: libc::SCHED_FIFO,
        has_priority: true,
        has_nice: false,
    },
];

/// Applies a policy; `false` when the nice level has to do instead.
fn apply_policy(config: &Config, policy: &Policy) -> bool {
    let mut priority = 0;
    if policy.has_priority {
        let wanted = config.get_number(GLOBAL, "process scheduling priority", 0);
        let (least, most) = sys::priorities(policy.id);
        let fitted = wanted.clamp(least.into(), most.max(least).into());
        if fitted != wanted {
            tracing::error!(
                "scheduler {} priority {wanted} is not within {least} to {most}. Using {fitted}.",
                policy.name
            );
        }
        priority = i32::try_from(fitted).unwrap_or(least);
    }
    match sys::set_scheduler(policy.id, priority) {
        Ok(()) => {
            tracing::info!(
                "Adjusted netdata scheduling policy to {}, with priority {priority}.",
                policy.name
            );
            !policy.has_nice
        }
        Err(e) => {
            tracing::error!(
                "Cannot adjust netdata scheduling policy to {}, with priority {priority}: {e}. Falling back to \
                 nice.",
                policy.name
            );
            false
        }
    }
}

/// `[global] process scheduling policy`, `process scheduling priority` and `process nice level`.
pub fn set_scheduling(config: &Config) {
    let wanted = config.get(GLOBAL, "process scheduling policy", "keep");
    if wanted != "keep" && wanted != "none" {
        let done = match POLICIES.iter().find(|p| p.name == wanted) {
            Some(policy) => apply_policy(config, policy),
            None => {
                tracing::error!("Unknown scheduling policy '{wanted}' - falling back to nice");
                false
            }
        };
        if !done {
            let level = config.get_number(GLOBAL, "process nice level", 0);
            let level = i32::try_from(level).unwrap_or(0);
            if let Err(e) = sys::nice(level) {
                tracing::error!("Cannot set netdata CPU nice level to {level}: {e}");
            }
        }
    }
    if let Ok((id, priority)) = sys::scheduler()
        && let Some(policy) = POLICIES.iter().find(|p| p.id == id)
    {
        tracing::info!(
            "Running with process scheduling policy '{}', priority {priority}, nice level {}",
            policy.name,
            sys::nice_level()
        );
    }
}

/// Whether nobody but root can replace what is in a directory: neither its entries nor the directory itself. `dir` has
/// no links in it.
fn is_only_for_root(dir: &Path) -> bool {
    dir.ancestors().all(|dir| {
        fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0)
    })
}

/// Where the links lead that a path ends with. `Err` has a link that somebody else could have made: root must not give away
/// what it names. The owner of a link says nothing, as an earlier run may have changed it.
fn follow(path: &Path) -> Result<PathBuf, PathBuf> {
    // as many as the kernel follows
    const MOST_LINKS: usize = 40;
    // without a slash at the end, which alone makes system calls follow the link
    let mut path: PathBuf = path.components().collect();
    for _ in 0..MOST_LINKS {
        let Ok(target) = fs::read_link(&path) else {
            return Ok(path);
        };
        let holder = path.parent().and_then(|dir| fs::canonicalize(dir).ok());
        match holder {
            Some(holder) if is_only_for_root(&holder) => {
                path = holder.join(target).components().collect();
            }
            _ => return Err(path),
        }
    }
    Err(path)
}

fn change_owner(path: &Path, owner: (u32, u32)) {
    let (uid, gid) = owner;
    let same = fs::symlink_metadata(path).is_ok_and(|m| (m.uid(), m.gid()) == owner);
    if !same && let Err(e) = lchown(path, Some(uid), Some(gid)) {
        tracing::error!("Cannot chown '{}' to {uid}:{gid}: {e}", path.display());
    }
}

/// Gives a directory of the daemon to its user, with the files in it. The directory may be a link, usually to another disk.
fn give(dir: &Path, owner: (u32, u32), recursive: bool) {
    match follow(dir) {
        Ok(target) => {
            change_owner(&target, owner);
            give_content(&target, owner, recursive);
        }
        Err(link) => {
            if !fs::metadata(dir).is_ok_and(|m| (m.uid(), m.gid()) == owner) {
                tracing::error!(
                    "'{}' is not given to {}:{}: '{}' is a link in a directory that others than root can write",
                    dir.display(),
                    owner.0,
                    owner.1,
                    link.display()
                );
            }
        }
    }
}

/// Links in it are changed, not followed.
fn give_content(dir: &Path, owner: (u32, u32), recursive: bool) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && recursive {
            change_owner(&path, owner);
            give_content(&path, owner, true);
        } else if kind.is_file() || recursive {
            change_owner(&path, owner);
        }
    }
}

/// What the user of the daemon must own.
pub struct Owned<'a> {
    pub directories: &'a Directories,
    pub run_dir: &'a Path,
    /// Those that are there.
    pub others: [PathBuf; 3],
    pub pid_file: Option<&'a File>,
    pub logger: &'a Logger,
}

impl Owned<'_> {
    fn give_to(&self, uid: Uid, gid: Gid) {
        let owner = (uid.as_raw(), gid.as_raw());
        let dirs = self.directories;
        give(self.run_dir, owner, false);
        give(&dirs.cache, owner, true);
        give(&dirs.lib, owner, false);
        give(&dirs.log, owner, false);
        give(&dirs.cloud, owner, false);
        for dir in self.others.iter().filter(|dir| dir.exists()) {
            give(dir, owner, false);
        }
        self.logger.chown(owner.0, owner.1);
        if let Some(file) = self.pid_file
            && let Err(e) = fchown(file, Some(owner.0), Some(owner.1))
        {
            tracing::error!("Cannot chown the pid file to {uid}:{gid}: {e}");
        }
        // a file that root opened for what the daemon writes there
        if let Err(e) = give_open(std::io::stderr(), owner) {
            tracing::error!("Cannot chown the file of stderr to {uid}:{gid}: {e}");
        }
    }
}

/// Gives the file behind a descriptor away, if it is a file: a terminal or a pipe stays whose it is.
fn give_open(open: impl AsFd, (uid, gid): (u32, u32)) -> std::io::Result<()> {
    let file = File::from(open.as_fd().try_clone_to_owned()?);
    let has = file.metadata()?;
    if has.is_file() && (has.uid(), has.gid()) != (uid, gid) {
        fchown(&file, Some(uid), Some(gid))?;
    }
    Ok(())
}

fn switch_to(user: &User) -> Result<(), String> {
    let name = CString::new(user.name.as_str()).map_err(|e| e.to_string())?;
    // only root may have other groups, and only for root is a failure worth a line
    let groups = nix::unistd::getgrouplist(&name, user.gid).and_then(|groups| setgroups(&groups));
    if let Err(e) = groups
        && Uid::effective().is_root()
    {
        tracing::error!(
            "Cannot set supplementary groups for user '{}': {e}",
            user.name
        );
    }
    setresgid(user.gid, user.gid, user.gid)
        .map_err(|e| format!("cannot switch to its group (gid: {}): {e}", user.gid))?;
    setresuid(user.uid, user.uid, user.uid)
        .map_err(|e| format!("cannot switch to it (uid: {}): {e}", user.uid))
}

/// Becomes the user of `[global] run as user`. As in C the daemon goes on with what it has when that fails.
pub fn become_user(name: &str, owned: &Owned<'_>) {
    let result = match User::from_name(name) {
        Ok(Some(user)) => {
            owned.give_to(user.uid, user.gid);
            switch_to(&user)
        }
        Ok(None) => Err("it is not present".to_owned()),
        Err(e) => Err(e.to_string()),
    };
    match result {
        Ok(()) => tracing::info!("Successfully switched to user '{name}'."),
        Err(e) => tracing::error!(
            "Cannot switch to user '{name}': {e}. Continuing with current privileges."
        ),
    }
}

/// The home directory of the user the daemon runs as.
pub fn home_of_user() -> Option<PathBuf> {
    User::from_uid(Uid::current()).ok().flatten().map(|u| u.dir)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn oom_scores_are_read_as_c_reads_them() {
        for (setting, expected) in [
            ("5", Ok(5)),
            ("-900", Ok(-900)),
            ("+7x", Ok(7)),
            ("5000", Ok(1000)),
            ("-5000", Ok(-1000)),
            ("no", Err(())),
            ("", Err(())),
        ] {
            assert_eq!(wanted_oom_score(setting), expected, "{setting:?}");
        }
    }

    #[test]
    fn links_are_followed_where_only_root_can_make_them() {
        let dir = tempfile::tempdir().unwrap();
        let (target, link) = (dir.path().join("target"), dir.path().join("link"));
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(follow(&target), Ok(target.clone()));
        assert_eq!(follow(Path::new("/none/at/all")), Ok("/none/at/all".into()));
        // also when root runs the tests
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(follow(&link), Err(link.clone()));
        assert_eq!(follow(&link.join("")), Err(link));
        assert!(!is_only_for_root(dir.path()));
        assert!(!is_only_for_root(&target.join("none")));
    }

    #[test]
    fn only_a_file_of_another_owner_is_given_away() {
        let file = tempfile::tempfile().unwrap();
        let has = file.metadata().unwrap();
        assert!(give_open(&file, (has.uid(), has.gid())).is_ok());
        let other = (has.uid().wrapping_add(1), has.gid());
        // only root can do it, and it is tried
        let tried = give_open(&file, other);
        assert_eq!(tried.is_ok(), Uid::effective().is_root());
        let pipe = std::io::pipe().unwrap().0;
        assert!(give_open(&pipe, other).is_ok());
    }

    #[test]
    fn the_pid_file_has_the_pid_and_a_line_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("netdata.pid");
        fs::write(&path, "a much longer old content").unwrap();
        assert!(write_pid_file(&path).is_some());
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("{}\n", std::process::id()));
        assert!(write_pid_file(&dir.path().join("none/x")).is_none());
    }
}
