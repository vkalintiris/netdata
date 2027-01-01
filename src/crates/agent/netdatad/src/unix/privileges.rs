// SPDX-License-Identifier: GPL-3.0-or-later
//! From the process that somebody started to the daemon: background, pid file, limits, scheduling, user.

use std::ffi::CString;
use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nd_config::Config;
use nd_config::sections::directories::Directories;
use nd_files::Owner;
use nd_log::{Logger, fatal};
use nd_sys::unix::{Identity, NotBecome, become_user, groups_of};
use nix::errno::Errno;
use nix::sys::stat::{Mode, umask};
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{ForkResult, Uid, User};

use super::sys;
use crate::settings;
use crate::start::Becoming;

/// The daemon needs more for the connections and files of even a small host.
const FEWEST_FILES: u64 = 1024;
/// How long a look-up of the user that fails is tried again.
const LOOKUP_PATIENCE: Duration = Duration::from_secs(5);

/// Allows as many open files as the administrator permits.
pub fn raise_open_files() {
    let (soft, hard) = match nd_sys::open_files_limits() {
        Ok(limits) => limits,
        Err(e) => {
            tracing::error!("getrlimit(RLIMIT_NOFILE) failed: {e}");
            return;
        }
    };
    tracing::info!("resources control: allowed file descriptors: soft = {soft}, max = {hard}");
    let mut now = hard;
    if let Err(e) = nd_sys::unix::set_open_files_limits(hard, hard) {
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
#[cfg(not(target_os = "macos"))]
fn detach(mut step: impl FnMut(&str)) {
    for (name, last) in [("fork1", false), ("fork2", true)] {
        step(name);
        match sys::fork() {
            Some(Ok(ForkResult::Parent { .. })) => sys::exit_now(0),
            Some(Ok(ForkResult::Child)) => {}
            Some(Err(e)) => fatal!("cannot fork: {e}"),
            None => fatal!("cannot fork: threads run already"),
        }
        if !last && let Err(e) = nix::unistd::setsid() {
            fatal!("Cannot become session leader: {e}");
        }
    }
}

/// The process runs in the background already, see [`super::background`]: its parent may end now.
#[cfg(target_os = "macos")]
fn detach(mut step: impl FnMut(&str)) {
    step("setsid");
    super::background::detach();
}

/// Where a crash may be told of. A handler opens the file by its path: as root only where nobody else decides what is
/// there.
fn crash_log(file: Option<&Path>) -> Option<&Path> {
    file.filter(|file| !Uid::effective().is_root() || nd_files::is_for_root_alone(file))
}

/// Writes the pid file. An error is logged only: nothing in the daemon reads it. `user` is who the daemon will run as.
fn write_pid_file(path: &Path, user: Option<u32>) -> Option<File> {
    let shown = path.display();
    let opened = if Uid::effective().is_root() {
        nd_files::open_pid_file(path, user)
    } else {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o644)
            .open(path)
    };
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

/// Runs `make` so that what it makes has exactly the modes that it asks for. Needs a process with one thread.
pub fn with_open_modes<T>(make: impl FnOnce() -> T) -> T {
    let before = umask(Mode::empty());
    let made = make();
    umask(before);
    made
}

/// New files are for the user and the group of the daemon only.
fn restrict_new_files() {
    umask(Mode::from_bits_truncate(0o007));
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
fn adjust_oom_score(config: &Config, environment: Option<&str>) {
    let Some(old) = nd_sys::unix::oom_score() else {
        tracing::info!("Out-Of-Memory (OOM) score setting is not supported on this system.");
        return;
    };
    let current = old.to_string();
    let default = environment.filter(|v| !v.is_empty()).unwrap_or(&current);
    let setting = settings::global::oom_score(config, default);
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
    if let Err(e) = nd_sys::unix::set_oom_score(wanted) {
        tracing::error!(
            "Failed to adjust my Out-Of-Memory (OOM) score to {wanted}: {e}. Running with {old}. (systemd systems \
             may change it via netdata.service)"
        );
        return;
    }
    match nd_sys::unix::oom_score() {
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
    /// `None` where the system does not have it.
    id: Option<i32>,
    has_priority: bool,
    has_nice: bool,
}

const POLICIES: [Policy; 6] = [
    Policy {
        name: "batch",
        id: nd_sys::unix::SCHED_BATCH,
        has_priority: false,
        has_nice: true,
    },
    Policy {
        name: "other",
        id: Some(libc::SCHED_OTHER),
        has_priority: false,
        has_nice: true,
    },
    Policy {
        name: "nice",
        id: Some(libc::SCHED_OTHER),
        has_priority: false,
        has_nice: true,
    },
    Policy {
        name: "idle",
        id: nd_sys::unix::SCHED_IDLE,
        has_priority: false,
        has_nice: false,
    },
    Policy {
        name: "rr",
        id: Some(libc::SCHED_RR),
        has_priority: true,
        has_nice: false,
    },
    Policy {
        name: "fifo",
        id: Some(libc::SCHED_FIFO),
        has_priority: true,
        has_nice: false,
    },
];

/// Applies a policy; `false` when the nice level has to do instead.
fn apply_policy(config: &Config, policy: &Policy, id: i32) -> bool {
    let mut priority = 0;
    if policy.has_priority {
        let wanted = settings::global::scheduling_priority(config);
        let (least, most) = nd_sys::unix::priorities(id);
        let fitted = wanted.clamp(least.into(), most.max(least).into());
        if fitted != wanted {
            tracing::error!(
                "scheduler {} priority {wanted} is not within {least} to {most}. Using {fitted}.",
                policy.name
            );
        }
        priority = i32::try_from(fitted).unwrap_or(least);
    }
    match nd_sys::unix::set_scheduler(id, priority) {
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

fn set_nice_level(config: &Config) {
    let level = settings::global::nice_level(config);
    let level = i32::try_from(level).unwrap_or(0);
    if let Err(e) = sys::nice(level) {
        tracing::error!("Cannot set netdata CPU nice level to {level}: {e}");
    }
}

/// `[global] process scheduling policy`, `process scheduling priority` and `process nice level`. Only the last one where
/// a process cannot have a policy, as with C.
fn set_scheduling(config: &Config) {
    if !nd_sys::unix::HAS_POLICIES {
        return set_nice_level(config);
    }
    let wanted = settings::global::scheduling_policy(config);
    if wanted != "keep" && wanted != "none" {
        let policy = POLICIES.iter().find(|p| p.name == wanted);
        let done = match policy.and_then(|policy| Some((policy, policy.id?))) {
            Some((policy, id)) => apply_policy(config, policy, id),
            None => {
                tracing::error!("Unknown scheduling policy '{wanted}' - falling back to nice");
                false
            }
        };
        if !done {
            set_nice_level(config);
        }
    }
    if let Ok((id, priority)) = nd_sys::unix::scheduler()
        && let Some(policy) = POLICIES.iter().find(|p| p.id == Some(id))
    {
        tracing::info!(
            "Running with process scheduling policy '{}', priority {priority}, nice level {}",
            policy.name,
            nd_sys::nice_level()
        );
    }
}

/// Gives a directory of the daemon to its user, with the files in it.
fn give_dir(dir: &Path, owner: Owner, recursive: bool) {
    for problem in nd_files::give_dir(dir, owner, recursive) {
        tracing::error!("{problem}");
    }
}

/// What the user of the daemon must own.
struct Owned<'a> {
    directories: &'a Directories,
    run_dir: &'a Path,
    /// Those that are there.
    others: &'a [PathBuf],
    pid_file: Option<&'a File>,
    logger: &'a Logger,
}

impl Owned<'_> {
    fn give_to(&self, owner: Owner) {
        let dirs = self.directories;
        give_dir(self.run_dir, owner, false);
        give_dir(&dirs.cache, owner, true);
        give_dir(&dirs.lib, owner, false);
        give_dir(&dirs.log, owner, false);
        give_dir(&dirs.cloud, owner, false);
        for dir in self.others.iter().filter(|dir| dir.exists()) {
            give_dir(dir, owner, false);
        }
        self.logger.chown(owner);
        let Owner { uid, gid } = owner;
        if let Some(file) = self.pid_file
            && let Err(e) = nd_files::give(file, owner)
        {
            tracing::error!("Cannot chown the pid file to {uid}:{gid}: {e}");
        }
    }
}

/// Finds a user. While the machine starts, a directory service can fail for a moment, or say that there is no such user.
/// Only root waits for it: nobody else can become another user.
fn look_up(name: &str) -> Result<User, String> {
    let start = Instant::now();
    let patience = if Uid::effective().is_root() {
        LOOKUP_PATIENCE
    } else {
        Duration::ZERO
    };
    loop {
        let problem = match User::from_name(name) {
            Ok(Some(user)) => return Ok(user),
            // some systems say it with an error
            Ok(None) | Err(Errno::ENOENT | Errno::ESRCH) => "there is no such user".to_owned(),
            Err(e) => format!("the look-up of the user failed: {e}"),
        };
        if start.elapsed() >= patience {
            return Err(problem);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The groups that root takes for a user. A directory service can know them, which a process that is a copy may not ask; on
/// macOS the question starts a thread.
fn groups_for(user: &User) -> Result<Vec<u32>, String> {
    if !Uid::effective().is_root() {
        // only root may change them
        return Ok(Vec::new());
    }
    CString::new(user.name.as_str())
        .map_err(io::Error::from)
        .and_then(|name| groups_of(&name, user.gid.as_raw()))
        .map_err(|e| format!("cannot find its groups: {e}"))
}

/// Takes the user, its group and these other groups. Root that fails is root still.
fn take(user: &User, groups: &[u32]) -> Result<(), String> {
    match become_user(user.uid.as_raw(), user.gid.as_raw(), groups) {
        // root needs none
        Err(NotBecome {
            what: Identity::Groups,
            error,
        }) if user.uid.is_root() => {
            tracing::error!("Cannot set the groups of the user '{}': {error}", user.name);
            Ok(())
        }
        done => done.map_err(|e| format!("{e} (uid: {}, gid: {})", user.uid, user.gid)),
    }
}

fn switch_to(user: &User) -> Result<(), String> {
    take(user, &groups_for(user)?)
}

/// Whether root can become a user: a child process does it, and says why not.
fn try_switch(user: &User) -> Result<(), String> {
    let groups = groups_for(user)?;
    let name = &user.name;
    // without an answer the real switch tells
    let unknown = |e: &dyn Display| {
        tracing::error!("Cannot try to become the user '{name}': {e}");
    };
    let (mut answer, mut to_parent) = match io::pipe() {
        Ok(pipe) => pipe,
        Err(e) => {
            unknown(&e);
            return Ok(());
        }
    };
    let child = match sys::fork() {
        Some(Ok(ForkResult::Child)) => {
            let tried = take(user, &groups);
            if let Err(why) = &tried {
                // the exit code says it too
                let _ = to_parent.write_all(why.as_bytes());
            }
            sys::exit_now(i32::from(tried.is_err()));
        }
        Some(Ok(ForkResult::Parent { child })) => child,
        Some(Err(e)) => {
            unknown(&e);
            return Ok(());
        }
        None => {
            unknown(&"threads run already");
            return Ok(());
        }
    };
    drop(to_parent);
    let mut why = String::new();
    // what is missing of the reason is no reason to go on
    let _ = answer.read_to_string(&mut why);
    loop {
        match waitpid(child, None) {
            Ok(WaitStatus::Exited(_, 0)) => return Ok(()),
            Err(Errno::EINTR) => {}
            Ok(_) if !why.is_empty() => return Err(why),
            Ok(status) => return Err(format!("the process that tried it ended: {status:?}")),
            Err(e) => {
                unknown(&e);
                return Ok(());
            }
        }
    }
}

/// Root is not to use what others linked in its directories: says which links these are, and what to do.
fn check_links<'a>(dirs: impl IntoIterator<Item = &'a Path>) -> Result<(), String> {
    let (first, all) = nd_files::links_of_others(dirs);
    if first.is_empty() {
        return Ok(());
    }
    let mut names: Vec<String> = first.iter().map(|l| format!("'{}'", l.display())).collect();
    if all > first.len() {
        names.push(format!("and {} more", all - first.len()));
    }
    Err(format!(
        "This runs as root, and root does not use links that others own in its directories: {}. Remove each link, or \
         run 'chown -h root LINK' for one that you want.",
        names.join(", ")
    ))
}

fn check_dirs(directories: &Directories, run_dir: &Path, others: &[PathBuf]) {
    let own = [
        run_dir,
        &directories.cache,
        &directories.lib,
        &directories.log,
        &directories.cloud,
    ];
    let others = others.iter().map(PathBuf::as_path);
    if let Err(e) = check_links(own.into_iter().chain(others)) {
        fatal!("{e}");
    }
}

/// Who the daemon runs as. Root knows it before it opens the first file, since it decides which links lead somewhere.
pub struct Account {
    name: String,
    /// Or why the process stays who it is.
    user: Result<User, String>,
}

impl Account {
    /// The user of `[global] run as user`, if this process can become it.
    pub fn find(name: &str) -> Self {
        let user = look_up(name).and_then(|user| {
            // only a container refuses this to root, and macOS has none; to ask for the groups would start a thread too early
            if !cfg!(target_os = "macos") && Uid::effective().is_root() && !user.uid.is_root() {
                try_switch(&user)?;
            }
            Ok(user)
        });
        Self {
            name: name.to_owned(),
            user,
        }
    }

    /// Who the daemon will run as: `None` for a root that stays root.
    pub fn uid(&self) -> Option<u32> {
        let now = Uid::effective();
        if !now.is_root() {
            return Some(now.as_raw());
        }
        self.user.as_ref().ok().map(|user| user.uid.as_raw())
    }

    /// Ends the start of a daemon that will be root and has links of others in its directories.
    pub fn check_links(&self, directories: &Directories, run_dir: &Path, others: &[PathBuf]) {
        if Uid::effective().is_root() && self.uid().is_none_or(|uid| uid == 0) {
            check_dirs(directories, run_dir, others);
        }
    }

    /// Becomes the user with all its groups, or stays root with those of root, as with `run as user = root`: a container
    /// may have no right to change the user.
    fn become_it(self, owned: &Owned<'_>) {
        let Self { name, user } = self;
        let uid = Uid::effective();
        if name.is_empty() && !uid.is_root() {
            // as a container that is started with a number has it
            tracing::info!("Running as the user with the id {uid}, which has no name here.");
            return;
        }
        let switched = user.and_then(|user| {
            owned.give_to(Owner {
                uid: user.uid.as_raw(),
                gid: user.gid.as_raw(),
            });
            switch_to(&user)
        });
        match switched {
            Ok(()) => tracing::info!("Successfully switched to user '{name}'."),
            Err(e) if uid.is_root() => {
                tracing::error!(
                    priority = "critical",
                    "The daemon stays root, as with 'run as user = root', since it cannot become the user '{name}': {e}. \
                     Its plugins and its web server run as root too. Set [global] run as user in netdata.conf, or allow \
                     the daemon to change its user."
                );
                // systemd starts it with the group of the user
                if let Err(e) = look_up("root").and_then(|root| switch_to(&root)) {
                    tracing::error!("Cannot take the groups of root: {e}");
                }
                owned.logger.will_run_as(0);
                check_dirs(owned.directories, owned.run_dir, owned.others);
                owned.give_to(Owner { uid: 0, gid: 0 });
            }
            Err(e) => tracing::error!(
                "Cannot switch to user '{name}': {e}. Continuing with current privileges."
            ),
        }
    }
}

/// Goes to the background, and takes the scheduling and the user that netdata.conf gives. Needs a process with one thread.
pub fn become_daemon(account: Account, daemon: &Becoming<'_>) {
    let Becoming {
        foreground,
        pid_file,
        settings,
        status,
        logger,
        leftovers,
        run_dir,
        others,
        log_file,
    } = daemon;
    let user = account.uid();
    if !foreground {
        detach(|part| {
            status.startup_step(&format!("become daemon - {part}"));
        });
        nd_log::let_go_of_output();
    }
    let pid_file = pid_file.and_then(|path| {
        status.startup_step("become daemon - write pid");
        let file = write_pid_file(path, user)?;
        leftovers.add(path);
        Some(file)
    });
    restrict_new_files();
    status.startup_step("become daemon - oom");
    let oom_score = std::env::var("OOMScoreAdjust").ok();
    adjust_oom_score(&settings.config, oom_score.as_deref());
    status.startup_step("become daemon - sched");
    set_scheduling(&settings.config);
    status.startup_step("become daemon - user");
    account.become_it(&Owned {
        directories: &settings.directories,
        run_dir,
        others,
        pid_file: pid_file.as_ref(),
        logger,
    });
    // until here a crash is told of on stderr
    sys::log_crashes_to(crash_log(*log_file));
}

/// Becomes the user of the daemon for the maintenance of its files in `dir`, if this is root.
pub fn work_as(name: &str, dir: &Path) -> Result<(), String> {
    if !Uid::effective().is_root() {
        return Ok(());
    }
    look_up(name)
        .and_then(|user| switch_to(&user))
        .map_err(|e| {
            format!(
                "Cannot become the user '{name}': {e}. To do this as root, put '-u root' before '-W'."
            )
        })?;
    if Uid::effective().is_root() {
        check_links([dir])?;
    }
    Ok(())
}

/// The home directory of the user the daemon runs as.
pub fn home_of_user() -> Option<PathBuf> {
    User::from_uid(Uid::current()).ok().flatten().map(|u| u.dir)
}

#[cfg(test)]
mod tests {
    use std::fs;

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
    fn the_pid_file_has_the_pid_and_a_line_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("netdata.pid");
        fs::write(&path, "a much longer old content").unwrap();
        assert!(write_pid_file(&path, None).is_some());
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("{}\n", std::process::id()));
        assert!(write_pid_file(&dir.path().join("none/x"), None).is_none());
    }
}
