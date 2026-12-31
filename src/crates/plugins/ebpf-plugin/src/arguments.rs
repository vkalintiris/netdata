// SPDX-License-Identifier: GPL-3.0-or-later
//! The arguments. The daemon gives only an interval; the others are for people who try the plugin by hand, and win over the configuration.

use crate::{config::Format, modules::MODULES};

pub const USAGE: &str = "\
  process, sync, swap, vfs, filesystem, disk, mount, hardirq, softirq, oomkill, shm, mdflush
                          only these modules, whatever the configuration says
  all                     charts also for applications and cgroups
  global                  no charts for cgroups
  return                  count errors too, which costs more
  core, legacy            only programs of this kind first
  Each may begin with one or two dashes.
";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Arguments {
    pub every: Option<u32>,
    /// Empty: those of the configuration.
    pub modules: Vec<&'static str>,
    pub apps: bool,
    pub cgroups: Option<bool>,
    pub errors: bool,
    pub format: Option<Format>,
}

impl Arguments {
    /// False for one that is not of this plugin.
    pub fn take(&mut self, argument: &str) -> bool {
        if let Ok(every) = argument.parse::<u32>() {
            if every > 0 {
                self.every.get_or_insert(every);
            }
            // all plugins have this one, so it is read there too
            return false;
        }
        let word = argument.strip_prefix('-').unwrap_or(argument);
        let word = word.strip_prefix('-').unwrap_or(word);
        match word {
            "all" => (self.apps, self.cgroups) = (true, Some(true)),
            "global" => self.cgroups = Some(false),
            "return" => self.errors = true,
            "legacy" => self.format = Some(Format::Legacy),
            "core" => self.format = Some(Format::Core),
            _ => match MODULES.iter().find(|module| module.name == word) {
                Some(module) => self.modules.push(module.name),
                None => return false,
            },
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(given: &str) -> (Arguments, Vec<&str>) {
        let mut arguments = Arguments::default();
        let unknown = given.split(' ').filter(|word| !arguments.take(word));
        let unknown = unknown.collect();
        (arguments, unknown)
    }

    #[test]
    fn with_dashes_and_without() {
        let (arguments, unknown) = parse("5 -swap --process mount --core -return nonsense");
        assert_eq!(arguments.modules, ["swap", "process", "mount"]);
        assert_eq!(arguments.every, Some(5));
        assert_eq!(arguments.format, Some(Format::Core));
        assert!(arguments.errors && !arguments.apps);
        assert_eq!(arguments.cgroups, None);
        assert_eq!(unknown, ["5", "nonsense"]);
    }

    #[test]
    fn the_last_word_about_cgroups_counts() {
        let (arguments, _) = parse("--all --global");
        assert!(arguments.apps);
        assert_eq!(arguments.cgroups, Some(false));
    }
}
