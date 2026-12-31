// SPDX-License-Identifier: GPL-3.0-or-later
//! `apps_groups.conf`: which processes are shown together, and under which name.
//!
//! A line is `name: word word ...`, where the words are [`Patterns`]. The first word of the file that names a process
//! decides. Two names are special: the words of `managers` name processes that only start others, and those of
//! `interpreters` programs that run scripts. Both have words from the start, which `clear` alone on a line removes.
//!
//! `apps.plugin` and `ebpf.plugin` make charts of the same groups, so both follow these rules. An [`Identity`] is what is
//! known of one process and gives it its name; [`AppGroups::of`] finds its group.

#![forbid(unsafe_code)]

use std::{
    io::{self, Read as _},
    path::Path,
};

mod file;
mod identity;
mod pattern;

pub use file::open;
pub use identity::{Identity, fit, line};
pub use pattern::Patterns;

use identity::INTERPRETERS;

/// Names of processes that only start others. What they start is grouped by its own name, and not with them.
#[cfg(target_os = "linux")]
const MANAGERS: &[&str] = &[
    "init",
    "systemd",
    "containerd-shim-runc-v2",
    "docker-init",
    "tini",
    "dumb-init",
    "openrc-run.sh",
    "crond",
    "gnome-shell",
    "plasmashell",
    "xfwm4",
    "*python3*bin/yugabyted*",
    // the parents of all plugins: the daemon, or the C daemon's own process for that, which has this name only on Linux
    "netdata",
    "spawn-plugins",
];
#[cfg(not(target_os = "linux"))]
const MANAGERS: &[&str] = &["init", "spawn-plugins"];

/// Bytes of the file that are read.
const LARGEST: u64 = 16 << 20;

pub struct AppGroups {
    /// In the order of the file.
    pub names: Vec<Box<str>>,
    words: Patterns,
    /// The place in `names` that each word belongs to.
    groups: Vec<usize>,
    managers: Patterns,
    pub interpreters: Patterns,
}

impl AppGroups {
    pub fn read(directory: &Path) -> io::Result<Self> {
        let mut text = Vec::new();
        open(&directory.join("apps_groups.conf"))?
            .take(LARGEST)
            .read_to_end(&mut text)?;
        Ok(Self::parse(&String::from_utf8_lossy(&text)))
    }

    pub fn parse(text: &str) -> Self {
        let mut managers: Vec<String> = Vec::new();
        managers.extend(MANAGERS.iter().map(|name| name.to_string()));
        let mut interpreters: Vec<String> = Vec::new();
        interpreters.extend(INTERPRETERS.iter().map(|name| name.to_string()));

        let mut groups = Self {
            names: Vec::new(),
            words: Patterns::default(),
            groups: Vec::new(),
            managers: Patterns::default(),
            interpreters: Patterns::default(),
        };
        for line in text.lines() {
            let mut words = words(line).into_iter();
            let Some(name) = words.next().filter(|name| !name.is_empty()) else {
                continue;
            };
            let words: Vec<String> = words.filter(|word| !word.is_empty()).collect();
            let list = match &*name {
                "managers" => &mut managers,
                "interpreters" => &mut interpreters,
                _ => {
                    groups.add(name, &words);
                    continue;
                }
            };
            if words == ["clear"] {
                list.clear();
            } else {
                list.extend(words);
            }
        }
        groups.managers = managers.iter().map(|word| &**word).collect();
        groups.interpreters = interpreters.iter().map(|word| &**word).collect();
        groups
    }

    /// Lines with the same name are one group.
    fn add(&mut self, name: String, words: &[String]) {
        if words.is_empty() {
            return;
        }
        let known = self.names.iter().position(|known| **known == *name);
        let group = known.unwrap_or(self.names.len());
        if known.is_none() {
            self.names.push(name.into());
        }
        for word in words {
            self.words.push(word);
            self.groups.push(group);
        }
    }

    /// The place in [`Self::names`] of the group of a process.
    pub fn of(&self, process: &Identity) -> Option<usize> {
        let word = self.words.first(process)?;
        self.groups.get(word).copied()
    }

    pub fn is_manager(&self, process: &Identity) -> bool {
        self.managers.any(process)
    }
}

/// The words of a line, between spaces, tabs and colons. One in quotes may have these too. A word that begins with `#`
/// ends the line.
fn words(line: &str) -> Vec<String> {
    let separates = |c: char| matches!(c, ' ' | '\t' | ':');
    let mut words = Vec::new();
    let mut rest = line.trim_end_matches('\r');
    loop {
        rest = rest.trim_start_matches(separates);
        let Some(first) = rest.chars().next().filter(|first| *first != '#') else {
            return words;
        };
        let (word, after) = if matches!(first, '"' | '\'') {
            let inner = rest.strip_prefix(first).unwrap_or(rest);
            inner.split_once(first).unwrap_or((inner, ""))
        } else {
            rest.split_at(rest.find(separates).unwrap_or(rest.len()))
        };
        words.push(word.to_string());
        rest = after;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(name: &str, command_line: &str) -> Identity {
        Identity {
            command: name.as_bytes().into(),
            name: name.into(),
            command_line: command_line.as_bytes().into(),
        }
    }

    fn group<'a>(groups: &'a AppGroups, name: &str) -> Option<&'a str> {
        let group = groups.of(&process(name, name))?;
        groups.names.get(group).map(|name| &**name)
    }

    #[test]
    fn lines_have_words_with_quotes_and_comments() {
        assert_eq!(
            words("sql: mysqld* postgres"),
            ["sql", "mysqld*", "postgres"]
        );
        assert_eq!(
            words("  a:\t'Plex Media Server' \"b:c\" # d"),
            ["a", "Plex Media Server", "b:c"]
        );
        assert_eq!(words("# a: b"), Vec::<String>::new());
        assert_eq!(words("a: b#c"), ["a", "b#c"]);
        assert_eq!(words("a: 'not closed"), ["a", "not closed"]);
        assert_eq!(words(""), Vec::<String>::new());
    }

    #[test]
    fn the_first_line_that_matches_wins() {
        let groups = AppGroups::parse("one: a b*\nempty:\ntwo: ab a *z\none: c\n");
        assert_eq!(groups.names, ["one".into(), "two".into()]);
        assert_eq!(group(&groups, "a"), Some("one"));
        assert_eq!(group(&groups, "ab"), Some("two"));
        assert_eq!(group(&groups, "bz"), Some("one"));
        assert_eq!(group(&groups, "c"), Some("one"));
        assert_eq!(group(&groups, "d"), None);
    }

    #[test]
    fn the_same_text_with_and_without_a_star_are_two_words() {
        let groups = AppGroups::parse("clam: clam* *clam\n");
        assert_eq!(group(&groups, "freshclam"), Some("clam"));
    }

    #[test]
    fn managers_and_interpreters_can_be_added_and_cleared() {
        let groups = AppGroups::parse("managers: supervisord\ninterpreters: ruby\n");
        assert!(groups.is_manager(&process("init", "")));
        assert!(groups.is_manager(&process("supervisord", "")));
        assert!(groups.interpreters.any(&process("ruby", "")));
        assert!(groups.interpreters.any(&process("bash", "")));

        let groups = AppGroups::parse("managers: clear\nmanagers: mine\n");
        assert!(!groups.is_manager(&process("init", "")));
        assert!(groups.is_manager(&process("mine", "")));
        assert!(groups.interpreters.any(&process("bash", "")));
    }

    #[test]
    fn the_file_that_is_installed_can_be_read() {
        let directory =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../collectors/apps.plugin");
        let groups = AppGroups::read(&directory).unwrap();
        assert!(groups.names.len() > 50);
        assert_eq!(group(&groups, "rsyncd-not"), None);
        assert_eq!(group(&groups, "freshclam"), Some("clam"));
    }
}
