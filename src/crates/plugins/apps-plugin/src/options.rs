// SPDX-License-Identifier: GPL-3.0-or-later
//! The arguments of the program besides those that all plugins have.

use nd_plugin::{End, Plugin};
use nd_text::duration;

use crate::system::{FILES, Host, System as _};

/// Whether to look at open files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Files {
    Yes,
    No,
    /// Until there are too many.
    Auto,
}

/// What the program does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Collect,
    /// Shows the processes as a tree with their targets, once.
    Print,
    /// Tells whether we may read what we need of other users.
    TestPermissions,
    /// Collects many times without a pause, to measure what that costs.
    ProfileSpeed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub mode: Mode,
    pub files: Files,
    /// Adds what ended children used to their parents.
    pub children: bool,
    /// Shows the time of virtual machines apart.
    pub guests: bool,
    /// Whether users, and groups of users, have charts.
    pub users: bool,
    pub user_groups: bool,
    /// The same for services of Windows.
    pub services: bool,
    pub detailed_uptime: bool,
    /// Everybody who may call the Function sees arguments, which can have secrets.
    pub show_arguments: bool,
    /// Seconds.
    pub files_cache: u32,
    /// Seconds in which all processes are asked for their part of shared memory; zero is never.
    pub proportional: u32,
    pub max_targets: usize,
    /// Seconds.
    pub retire_after: u32,
}

impl Settings {
    pub const DEFAULT: Self = Self {
        mode: Mode::Collect,
        files: FILES,
        children: true,
        guests: false,
        users: true,
        user_groups: true,
        services: true,
        detailed_uptime: false,
        show_arguments: false,
        files_cache: 60,
        proportional: 0,
        max_targets: 500,
        retire_after: 3600,
    };

    pub fn read(plugin: &mut Plugin) -> Result<Self, End> {
        let mut settings = Self::DEFAULT;
        plugin.arguments(|argument, more| settings.take(argument, more))?;
        Ok(settings)
    }

    /// False for an argument that is none of ours.
    fn take(
        &mut self,
        argument: &str,
        more: &mut dyn Iterator<Item = String>,
    ) -> Result<bool, String> {
        match argument {
            "print" | "-print" | "--print" => self.mode = Mode::Print,
            "test-permissions" | "-t" => self.mode = Mode::TestPermissions,
            "profile-speed" => self.mode = Mode::ProfileSpeed,
            "with-files" => self.files = Files::Yes,
            "no-files" | "without-files" => self.files = Files::No,
            "with-childs" => self.children = true,
            "no-childs" | "without-childs" => self.children = false,
            "with-guest" => self.guests = true,
            "no-guest" | "without-guest" => self.guests = false,
            "no-users" | "without-users" => self.users = false,
            "no-groups" | "without-groups" => self.user_groups = false,
            "no-services" | "without-services" if Host::KNOWN.titles => self.services = false,
            "with-detailed-uptime" => self.detailed_uptime = true,
            "with-function-cmdline" => self.show_arguments = true,
            "retire-targets-after" => self.retire_after = number(more, 0, "seconds")?,
            "max-targets" => self.max_targets = number(more, 1, "targets")? as usize,
            "fds-cache-secs" => {
                let value = more.next().ok_or("needs a number of seconds")?;
                // less than nothing is none
                self.files_cache = if value.starts_with('-') {
                    0
                } else {
                    parse(&value, 0).ok_or(format!("'{value}' is no number of seconds"))?
                };
            }
            "--pss" => {
                let value = more.next().ok_or("needs a time as 5m or 300s, or 'off'")?;
                let seconds = duration::parse(&value, "s", "s")
                    .filter(|seconds| *seconds <= i32::MAX.into())
                    .ok_or(format!("'{value}' is no time as 5m or 300s, and not 'off'"))?;
                self.proportional = u32::try_from(seconds).unwrap_or(0);
            }
            // the frequency, which all plugins read: here none is an error and not the default
            _ if parse(argument, 0) == Some(0) => {
                return Err("the frequency is at least 1 second".into());
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn parse(value: &str, least: u32) -> Option<u32> {
    let number = value.trim().parse().ok()?;
    (least..=i32::MAX.cast_unsigned())
        .contains(&number)
        .then_some(number)
}

fn number(more: &mut dyn Iterator<Item = String>, least: u32, what: &str) -> Result<u32, String> {
    let value = more.next().ok_or(format!("needs a number of {what}"))?;
    parse(&value, least).ok_or(format!(
        "'{value}' is no number of {what} of at least {least}"
    ))
}

/// The part of the usage that is about these. The others are accepted too, but what they are about is not known here.
#[cfg(windows)]
pub const USAGE: &str =
    "  print                   show the processes as a tree with their groups, and exit
  test-permissions, -t    tell whether the rights suffice, and exit
  without-users           no charts of users
  without-services        no charts of services
  with-detailed-uptime    charts of the least, average and most uptime
  with-function-cmdline   show the arguments of processes to all who may call the
                          Function; they can have passwords, so this is a risk
  retire-targets-after N  remove the charts of what had no process for N seconds, but
                          not those of apps_groups.conf (default: 3600)
  max-targets N           charts for at most N applications, users and services each;
                          the rest is counted in 'other' (default: 500)
";
/// The part of the usage that is about these.
#[cfg(unix)]
pub const USAGE: &str =
    "  print                   show the processes as a tree with their groups, and exit
  test-permissions, -t    tell whether the rights suffice, and exit
  with-files              enable / disable what is about open files
  without-files           (default: enabled, but not for processes with too many;
                          disabled on FreeBSD and macOS)
  with-childs             enable / disable adding what ended children used to their
  without-childs          parents (default: enabled)
  with-guest              enable / disable charts of the time of virtual machines
  without-guest           (default: disabled)
  without-users           no charts of users
  without-groups          no charts of groups of users
  with-detailed-uptime    charts of the least, average and most uptime
  with-function-cmdline   show the arguments of processes to all who may call the
                          Function; they can have passwords, so this is a risk
  retire-targets-after N  remove the charts of what had no process for N seconds, but
                          not those of apps_groups.conf (default: 3600)
  max-targets N           charts for at most N applications, users and groups each;
                          the rest is counted in 'other' (default: 500)
  fds-cache-secs N        look at an open file again after at most N seconds
                          (default: 60)
  --pss TIME              estimate the part of shared memory of each process, with a
                          sample of each in this time, as 5m or 300s (default: off)
";

#[cfg(test)]
mod tests {
    use super::*;

    fn read(arguments: &[&str]) -> Result<Settings, String> {
        let mut settings = Settings::DEFAULT;
        let mut more = arguments.iter().map(|argument| (*argument).to_string());
        while let Some(argument) = more.next() {
            if !settings.take(&argument, &mut more)? {
                return Err(format!("unknown {argument}"));
            }
        }
        Ok(settings)
    }

    #[test]
    fn arguments_are_read() {
        let expected = Settings {
            files: Files::No,
            children: false,
            guests: true,
            users: false,
            retire_after: 7,
            max_targets: 3,
            files_cache: 0,
            proportional: 300,
            ..Settings::DEFAULT
        };
        let given = "no-files without-childs with-guest no-users retire-targets-after 7 max-targets 3 \
            fds-cache-secs -5 --pss 5m";
        let given: Vec<&str> = given.split_whitespace().collect();
        assert_eq!(read(&given), Ok(expected));
        assert_eq!(read(&["--pss", "off"]), Ok(Settings::DEFAULT));
    }

    #[test]
    fn wrong_arguments_are_refused() {
        for given in [
            &["0"][..],
            &["max-targets", "0"],
            &["max-targets"],
            &["retire-targets-after", "-1"],
            &["retire-targets-after", "2147483648"],
            &["fds-cache-secs", "x"],
            &["--pss", "soon"],
            &["--pss"],
        ] {
            assert!(read(given).is_err(), "{given:?}");
        }
    }
}
