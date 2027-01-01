// SPDX-License-Identifier: GPL-3.0-or-later
//! The options of the command line, taken one after the other as C's `getopt()` loop does: `-c` loads the file at once,
//! and the options after it change what it said.

use std::ffi::c_int;
use std::path::PathBuf;
use std::sync::Arc;

use nd_config::sections::global;
use nd_config::{Config, Facts, NetdataConf, Startup};

use crate::{built, help, tools};

/// How the daemon is to run.
pub struct Launch {
    pub config: Arc<Config>,
    /// What `-W set2 cloud` gave.
    pub cloud: Arc<Config>,
    pub facts: Facts,
    pub startup: Startup,
    /// `-D`.
    pub foreground: bool,
    /// `-P`.
    pub pid_file: Option<PathBuf>,
}

pub enum Outcome {
    Run(Box<Launch>),
    /// The command line asked for something else, which is done.
    Exit(u8),
}

/// What the options gave so far.
pub struct CommandLine {
    pub config: Arc<Config>,
    /// cloud.conf. Only `-W set2` writes it before the file is read.
    pub cloud: Arc<Config>,
    pub facts: Facts,
    pub startup: Option<Startup>,
}

impl CommandLine {
    fn new() -> Self {
        Self {
            config: Arc::new(Config::new()),
            cloud: Arc::new(Config::new()),
            facts: nd_config::host::gather(built::paths()),
            startup: None,
        }
    }

    /// Loads the default files when no `-c` was given.
    pub fn loaded(mut self) -> (Arc<Config>, Facts, Startup) {
        let startup = self
            .startup
            .take()
            .unwrap_or_else(|| NetdataConf::load(&self.config, &self.facts, None, false));
        (self.config, self.facts, startup)
    }
}

/// The options that have a value.
const WITH_VALUE: [char; 8] = ['c', 'P', 'i', 'p', 's', 't', 'u', 'W'];

/// Whether `-W keepopenfds` is there. It is asked before the parse: the files are closed first of all, so that none
/// that the daemon opened goes with them.
pub fn keeps_open_files(arguments: &[String]) -> bool {
    arguments.iter().any(|a| a == "-Wkeepopenfds")
        || arguments.windows(2).any(|w| w == ["-W", "keepopenfds"])
}

/// The file that the last `-c` names.
pub fn configuration(arguments: Vec<String>) -> Option<String> {
    let mut words = Words {
        words: arguments.into_iter(),
        letters: String::new(),
    };
    let mut found = None;
    while let Some(letter) = words.letter() {
        if !WITH_VALUE.contains(&letter) {
            continue;
        }
        let value = words.value()?;
        if letter == 'c' {
            found = Some(value);
        }
    }
    found
}

/// The open file that `-c` names, as `-c <(...)` does in a shell. It must stay open until the parse reads it.
pub fn open_configuration(arguments: Vec<String>) -> Option<c_int> {
    let file = configuration(arguments)?;
    let number = file
        .strip_prefix("/dev/fd/")
        .or_else(|| file.strip_prefix("/proc/self/fd/"))?;
    number.parse().ok()
}

/// The help with the file that is read when `-c` names none.
fn help_text(line: &CommandLine) -> String {
    let file = line.facts.paths.config.join("netdata.conf");
    help::help(&file.display().to_string())
}

fn usage(line: &CommandLine, problem: &str) -> Outcome {
    eprintln!("{problem}");
    eprint!("{}", help_text(line));
    Outcome::Exit(1)
}

/// The arguments as `getopt()` walks them: letters may be joined, the value of an option is the rest of its word or the
/// next one, and words that belong to no option are skipped.
struct Words {
    words: std::vec::IntoIter<String>,
    letters: String,
}

impl Words {
    fn letter(&mut self) -> Option<char> {
        while self.letters.is_empty() {
            let word = self.words.next()?;
            if word == "--" {
                return None;
            }
            if let Some(letters) = word.strip_prefix('-') {
                letters.clone_into(&mut self.letters);
            }
        }
        Some(self.letters.remove(0))
    }

    fn value(&mut self) -> Option<String> {
        if self.letters.is_empty() {
            self.words.next()
        } else {
            Some(std::mem::take(&mut self.letters))
        }
    }

    fn values<const N: usize>(&mut self) -> Option<[String; N]> {
        let values: Vec<String> = self.words.by_ref().take(N).collect();
        values.try_into().ok()
    }
}

/// `arguments` are without the name of the program.
pub fn parse(arguments: Vec<String>) -> Outcome {
    let mut words = Words {
        words: arguments.into_iter(),
        letters: String::new(),
    };
    let mut line = CommandLine::new();
    let mut foreground = false;
    let mut pid_file = None;

    while let Some(letter) = words.letter() {
        match letter {
            'D' => foreground = true,
            'd' => foreground = false,
            'h' => {
                print!("{}", help_text(&line));
                return Outcome::Exit(0);
            }
            'v' | 'V' => {
                println!("netdata {}", built::VERSION);
                return Outcome::Exit(0);
            }
            _ if WITH_VALUE.contains(&letter) => {
                let Some(value) = words.value() else {
                    return usage(&line, &format!("The option -{letter} needs an argument"));
                };
                let set = |section, name| line.config.set(section, name, &value);
                match letter {
                    'c' => {
                        let file = PathBuf::from(&value);
                        let startup =
                            NetdataConf::load(&line.config, &line.facts, Some(&file), true);
                        if !startup.loaded {
                            tracing::error!("Cannot load configuration file {value}.");
                            return Outcome::Exit(1);
                        }
                        line.startup = Some(startup);
                    }
                    // the daemon changes its directory before it writes the file
                    'P' => {
                        pid_file = Some(std::path::absolute(&value).unwrap_or(value.into()));
                    }
                    'i' => set("web", "bind to"),
                    'p' => set("web", "default port"),
                    's' => set("global", "host access prefix"),
                    't' => set("db", "update every"),
                    'u' => set("global", "run as user"),
                    _ => match advanced(&value, &mut words, line) {
                        Ok(kept) => line = kept,
                        Err(outcome) => return outcome,
                    },
                }
            }
            other => return usage(&line, &format!("Unknown parameter '{other}'")),
        }
    }

    let cloud = line.cloud.clone();
    let (config, facts, mut startup) = line.loaded();
    // an option after -c changes what the file said
    startup.run_as_user = global::run_as_user(&config, &facts);
    Outcome::Run(Box::new(Launch {
        config,
        cloud,
        facts,
        startup,
        foreground,
        pid_file,
    }))
}

/// The `-W` options. Those that do not end the program give the command line back.
fn advanced(name: &str, words: &mut Words, line: CommandLine) -> Result<CommandLine, Outcome> {
    let code = match name {
        "set" => {
            let Some([section, key, value]) = words.values() else {
                eprint!("{}", help::SET);
                return Err(Outcome::Exit(1));
            };
            line.config.set_default(&section, &key, &value);
            return Ok(line);
        }
        "get" => {
            let Some([section, key, default]) = words.values() else {
                eprint!("{}", help::GET);
                return Err(Outcome::Exit(1));
            };
            if line.startup.is_none() {
                eprintln!(
                    "warning: no configuration file has been loaded. Use -c CONFIG_FILE, before -W get. Using \
                     default config."
                );
            }
            println!("{}", tools::get(line, "netdata", &section, &key, &default));
            0
        }
        "set2" => {
            let Some([file, section, key, value]) = words.values() else {
                eprint!("{}", help::SET2);
                return Err(Outcome::Exit(1));
            };
            let config = if file == "cloud" {
                &line.cloud
            } else {
                &line.config
            };
            config.set_default(&section, &key, &value);
            return Ok(line);
        }
        "get2" => {
            let Some([file, section, key, default]) = words.values() else {
                eprint!("{}", help::GET2);
                return Err(Outcome::Exit(1));
            };
            if line.startup.is_none() {
                eprintln!(
                    "warning: no configuration file has been loaded. Use -c CONFIG_FILE, before -W get. Using \
                     default config."
                );
            }
            println!("{}", tools::get(line, &file, &section, &key, &default));
            0
        }
        "cmakecache" => tools::cmake_cache(&line.facts.paths.stock_data),
        // done before anything else, see `keeps_open_files`
        "keepopenfds" => return Ok(line),
        "simple-pattern" => {
            let Some([pattern, text]) = words.values() else {
                eprint!("{}", help::SIMPLE_PATTERN);
                return Err(Outcome::Exit(1));
            };
            tools::simple_pattern(&pattern, &text)
        }
        "buildinfo" => tools::build_info(line, false),
        "buildinfojson" => tools::build_info(line, true),
        "sqlite-meta-recover" => tools::sqlite(line, tools::Sqlite::Recover),
        "sqlite-compact" => tools::sqlite(line, tools::Sqlite::Compact),
        "sqlite-analyze" => tools::sqlite(line, tools::Sqlite::Analyze),
        "sqlite-alert-cleanup" => tools::sqlite(line, tools::Sqlite::AlertCleanup),
        // service files in use give it; the size of the stacks is `[global] pthread stack size`
        _ if name.starts_with("stacksize=") => {
            if let Some(size) = name.strip_prefix("stacksize=") {
                line.config.set("global", "pthread stack size", size);
            }
            return Ok(line);
        }
        _ => return Err(usage(&line, &format!("Unknown -W parameter '{name}'"))),
    };
    Err(Outcome::Exit(code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_configuration_that_a_shell_opened_is_found() {
        for (arguments, expected) in [
            (vec!["-D", "-c", "/dev/fd/63"], Some(63)),
            (vec!["-Dc/proc/self/fd/9", "-P", "x"], Some(9)),
            (vec!["-P", "-c", "/dev/fd/63"], None),
            (vec!["-c", "/etc/netdata.conf"], None),
            (vec!["-c"], None),
        ] {
            let arguments: Vec<String> = arguments.into_iter().map(str::to_owned).collect();
            let shown = format!("{arguments:?}");
            assert_eq!(open_configuration(arguments), expected, "{shown}");
        }
    }
}
