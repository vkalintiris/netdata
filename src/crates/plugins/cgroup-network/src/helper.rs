// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs `cgroup-network-helper.sh` as root.

use std::{
    ffi::{OsStr, OsString},
    io::{BufRead, BufReader, Read},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
};

use nix::{
    sys::wait::{Id, WaitPidFlag, waitid},
    unistd::Pid,
};

use crate::{deadline, logging::Choice, pairs::Pairs};

/// Fixed by the build: a path from the environment or from the place of this binary could be the caller's.
const BUILT_FOR: Option<&str> = option_env!("NETDATA_BUILD_PLUGINS_DIR");
const PACKAGED: &str = "/usr/libexec/netdata/plugins.d";
const SCRIPT: &str = "cgroup-network-helper.sh";
const PATH: &str = "/bin:/sbin:/usr/bin:/usr/sbin:/usr/local/bin:/usr/local/sbin";
const OUTPUT_LIMIT: u64 = 1 << 20;

pub struct Helper {
    environment: [Option<(&'static str, OsString)>; 5],
}

impl Helper {
    pub fn new(host_prefix: &Path, logging: &Choice) -> Self {
        let environment = [
            Some(("PATH", PATH.into())),
            Some(("NETDATA_HOST_PREFIX", host_prefix.into())),
            Some(("NETDATA_LOG_METHOD", logging.method.into())),
            logging
                .format
                .map(|format| ("NETDATA_LOG_FORMAT", format.into())),
            // it may be made quieter than it is, not more verbose
            logging.level.map(|level| {
                let level = if level == "debug" { "info" } else { level };
                ("NETDATA_LOG_LEVEL", level.into())
            }),
        ];
        Self { environment }
    }

    fn command(&self, script: &Path, option: &OsStr, value: &OsStr) -> Command {
        let mut command = Command::new(script);
        command
            .arg(option)
            .arg(value)
            .env_clear()
            .envs(self.environment.iter().flatten().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // so that it can be killed with what it started
            .process_group(0);
        command
    }

    /// Adds what the installed helper prints.
    pub fn run(&self, option: &OsStr, value: &OsStr, pairs: &mut Pairs) {
        if BUILT_FOR.is_none() && !cfg!(debug_assertions) {
            tracing::error!(
                source = "collector",
                "BROKEN BUILD: NETDATA_BUILD_PLUGINS_DIR was not set; the helper is looked for in {PACKAGED}"
            );
        }
        let script = Path::new(BUILT_FOR.unwrap_or(PACKAGED)).join(SCRIPT);
        self.run_script(&script, option, value, pairs);
    }

    /// Its errors go to our stderr, and its exit code says nothing more than its lines.
    fn run_script(&self, script: &Path, option: &OsStr, value: &OsStr, pairs: &mut Pairs) {
        let mut child = match self.command(script, option, value).spawn() {
            Ok(child) => child,
            Err(error) => {
                tracing::error!(
                    source = "collector",
                    "cannot run '{}': {error}",
                    script.display()
                );
                return;
            }
        };
        let pid = i32::try_from(child.id()).ok().map(Pid::from_raw);
        deadline::set_helper(pid);
        if let Some(output) = child.stdout.take() {
            read_lines(output.take(OUTPUT_LIMIT), pairs);
        }
        reap(child, pid);
    }
}

fn reap(mut child: Child, pid: Option<Pid>) {
    // wait first without reaping: until then the number of the group cannot be another's
    if let Some(pid) = pid {
        let _ = waitid(Id::Pid(pid), WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT);
    }
    deadline::set_helper(None);
    if let Err(error) = child.wait() {
        tracing::debug!(source = "collector", "cannot wait for the helper: {error}");
    }
}

fn read_lines(output: impl Read, pairs: &mut Pairs) {
    for line in BufReader::new(output).split(b'\n').map_while(Result::ok) {
        let mut words = line.trim_ascii().splitn(2, |byte| *byte == b' ');
        if let (Some(host), Some(guest)) = (words.next(), words.next())
            && !host.is_empty()
            && !guest.is_empty()
        {
            pairs.add(host, guest);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{thread, time::Duration, time::Instant};

    use crate::{environment::Environment, test_support::tree};

    use super::*;

    fn environment(caller: &[(&str, &str)]) -> Vec<(String, String)> {
        let variable = |name: &str| {
            let value = caller.iter().find(|(known, _)| *known == name);
            value.map(|(_, value)| OsString::from(value))
        };
        let logging = Environment::from_variables(&variable).logging;
        let helper = Helper::new(Path::new("/host"), &logging);
        let command = helper.command(Path::new("/x"), "--pid".as_ref(), "1".as_ref());
        let variables = command.get_envs().filter_map(|(name, value)| {
            let value = value?.to_string_lossy().into_owned();
            Some((name.to_string_lossy().into_owned(), value))
        });
        variables.collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned = expected.iter().map(|(k, v)| (k.to_string(), v.to_string()));
        owned.collect()
    }

    #[test]
    fn the_helper_gets_nothing_of_the_caller_but_the_logging() {
        let given = environment(&[
            ("PATH", "/tmp/evil"),
            ("BASH_ENV", "/tmp/evil"),
            ("NETDATA_CGROUP_NETWORK_HELPER_DEBUG", "1"),
            ("NETDATA_LOG_METHOD", "/tmp/file"),
            ("NETDATA_LOG_FORMAT", "$(evil)"),
        ]);
        let expected = pairs(&[
            ("NETDATA_HOST_PREFIX", "/host"),
            ("NETDATA_LOG_METHOD", "stderr"),
            ("PATH", PATH),
        ]);
        assert_eq!(given, expected);
    }

    #[test]
    fn the_logging_of_the_daemon_is_passed_on() {
        let given = environment(&[
            ("NETDATA_LOG_METHOD", "journal"),
            ("NETDATA_LOG_FORMAT", "json"),
            ("NETDATA_LOG_LEVEL", "debug"),
        ]);
        let expected = pairs(&[
            ("NETDATA_HOST_PREFIX", "/host"),
            ("NETDATA_LOG_FORMAT", "json"),
            ("NETDATA_LOG_LEVEL", "info"),
            ("NETDATA_LOG_METHOD", "journal"),
            ("PATH", PATH),
        ]);
        assert_eq!(given, expected);
        let quiet = environment(&[("NETDATA_LOG_LEVEL", "err")]);
        assert!(quiet.contains(&("NETDATA_LOG_LEVEL".into(), "error".into())));
    }

    #[test]
    fn lines_without_two_names_are_skipped() {
        let mut pairs = Pairs::default();
        read_lines(
            &b"\n  tap0 tap0  \nalone\nvnet1 br0_vnet1\n"[..],
            &mut pairs,
        );
        let mut out = Vec::new();
        pairs.write_to(&mut out).unwrap();
        assert_eq!(out, b"tap0 tap0\nvnet1 br0_vnet1\n");
    }

    #[test]
    fn a_hung_helper_is_killed_with_its_children() {
        // the children hold the pipe: it ends only when all of them are gone
        let dir = tree(&[("script", "echo a b\nsleep 60 &\nsleep 60\n")]);
        let script = dir.path().join("script");
        let helper = Helper::new(dir.path(), &Choice::new(None, None, None));
        let start = Instant::now();
        let running = thread::spawn(move || {
            let mut pairs = Pairs::default();
            let shell = Path::new("/bin/sh");
            helper.run_script(shell, script.as_os_str(), "".as_ref(), &mut pairs);
            pairs
        });
        while !running.is_finished() && start.elapsed() < Duration::from_secs(30) {
            thread::sleep(Duration::from_millis(50));
            deadline::kill_helper();
        }
        assert!(running.is_finished());
        assert!(start.elapsed() < Duration::from_secs(30));
    }
}
