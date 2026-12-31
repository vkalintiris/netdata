// SPDX-License-Identifier: GPL-3.0-or-later
use crate::{About, End};

/// Intervals of a day and more are mistakes.
const TOO_LONG: u32 = 86400;

/// What [`Plugin::arguments`](crate::Plugin::arguments) does with an argument that nobody knows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unknown {
    /// Shows the usage and ends.
    #[default]
    Refuse,
    /// Says so in the log and goes on.
    Ignore,
    /// The same, and `version` and `help` count only as the first word. For a plugin that never had them: the words after the
    /// interval come from netdata.conf, where they must not begin to end it.
    IgnoreAfterFirst,
}

/// The arguments that all plugins have.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Common {
    pub every: Option<u32>,
    pub debug: bool,
}

pub(crate) fn usage(about: &About) -> String {
    let About {
        name,
        summary,
        options,
        ..
    } = about;
    let version = about.version;
    format!(
        "\n {name} {version}\n {summary}\n\n Usage: {name} [OPTIONS] [COLLECTION_FREQUENCY]\n\n Available options:\n\n  \
         COLLECTION_FREQUENCY    data collection frequency in seconds\n  debug                   verbose output\n  \
         version, -v, -V, --version\n                          print the version and exit\n  \
         help, -h, --help        print this message and exit\n{options}\n"
    )
}

/// Reads them all. `own` gets each argument first, with those after it.
pub(crate) fn parse(
    about: &About,
    given: impl IntoIterator<Item = String>,
    mut own: impl FnMut(&str, &mut dyn Iterator<Item = String>) -> Result<bool, String>,
) -> Result<Common, End> {
    let mut common = Common::default();
    let mut given = given.into_iter();
    let mut is_first = true;
    while let Some(argument) = given.next() {
        let was_first = std::mem::replace(&mut is_first, false);
        match own(&argument, &mut given) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(reason) => return Err(End::Usage(format!("{argument}: {reason}"))),
        }
        let answers = was_first || about.unknown != Unknown::IgnoreAfterFirst;
        match argument.as_str() {
            "debug" => common.debug = true,
            "version" | "-v" | "-V" | "-version" | "--version" if answers => {
                return Err(End::Answer(format!("{} {}\n", about.name, about.version)));
            }
            "-h" | "--help" if answers => return Err(End::Usage(String::new())),
            "help" if was_first || about.unknown == Unknown::Refuse => {
                return Err(End::Usage(String::new()));
            }
            number if common.every.is_none() && interval(number).is_some() => {
                common.every = interval(number);
            }
            _ if about.unknown != Unknown::Refuse => {
                tracing::error!("ignoring the argument '{argument}'");
            }
            _ => return Err(End::Usage(format!("cannot understand '{argument}'"))),
        }
    }
    Ok(common)
}

fn interval(text: &str) -> Option<u32> {
    let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
    let seconds = text.parse().ok().filter(|_| is_number);
    seconds.filter(|seconds| *seconds < TOO_LONG)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABOUT: About = About {
        name: "x.plugin",
        ..About::DEFAULT
    };

    fn parsed(about: &About, given: &[&str]) -> Result<Common, End> {
        parse(
            about,
            given.iter().map(|one| (*one).to_owned()),
            |one, more| match one {
                "--limit" => match more.next().as_deref() {
                    Some("5") => Ok(true),
                    _ => Err("needs a number".into()),
                },
                _ => Ok(false),
            },
        )
    }

    #[test]
    fn all_plugins_know_the_frequency_and_debug() {
        let common = parsed(&ABOUT, &["--limit", "5", "10", "debug"]).unwrap();
        assert_eq!((common.every, common.debug), (Some(10), true));
        assert_eq!(parsed(&ABOUT, &[]).unwrap(), Common::default());
        assert_eq!(parsed(&ABOUT, &["86399"]).unwrap().every, Some(86399));
        assert!(matches!(parsed(&ABOUT, &["86400"]), Err(End::Usage(_))));
        assert!(matches!(
            parsed(&ABOUT, &["99999999999"]),
            Err(End::Usage(_))
        ));
        assert!(matches!(parsed(&ABOUT, &["--limit"]), Err(End::Usage(_))));
        assert!(matches!(parsed(&ABOUT, &["-V"]), Err(End::Answer(_))));
    }

    #[test]
    fn what_nobody_knows() {
        assert!(matches!(parsed(&ABOUT, &["-x"]), Err(End::Usage(_))));
        let about = About {
            unknown: Unknown::Ignore,
            ..ABOUT
        };
        let words = ["-x", "86400", "3", "help"];
        assert_eq!(parsed(&about, &words).unwrap().every, Some(3));
        assert!(matches!(parsed(&about, &["3", "-v"]), Err(End::Answer(_))));
        assert!(matches!(parsed(&about, &["3", "-h"]), Err(End::Usage(_))));
    }

    #[test]
    fn version_and_help_only_as_the_first_word() {
        let about = About {
            unknown: Unknown::IgnoreAfterFirst,
            ..ABOUT
        };
        let words = ["3", "-v", "version", "-h", "--help", "help", "debug"];
        let common = parsed(&about, &words).unwrap();
        assert_eq!((common.every, common.debug), (Some(3), true));
        assert!(matches!(parsed(&about, &["-v"]), Err(End::Answer(_))));
        assert!(matches!(parsed(&about, &["help"]), Err(End::Usage(_))));
    }
}
