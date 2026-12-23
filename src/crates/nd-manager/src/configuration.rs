// SPDX-License-Identifier: GPL-3.0-or-later

//! What the administrator decides, in `/etc/netdata-manager/config.yaml`.
//!
//! ```yaml
//! # stable or nightly. Without it, the channel that the 'netdata' package came from.
//! channel: stable
//! # Exactly these components, and those they need. Without it, nd-manager detects them once and keeps the choice.
//! components: [apps, go]
//! # Whether the service downloads and installs releases by itself, also the first one. It is on by default. With
//! # 'package', it installs the release with the version of the 'netdata' package, and no newer one.
//! updates: true
//! # The user of the Agent and of most plugins. The option --user of the service comes first.
//! user: netdata
//! # When it may do so, in local time. Hours that pass midnight belong to the day on which they begin.
//! window: {days: [sat, sun], hours: 2-5}
//! # See `nd_fetch::Config`.
//! download:
//!   sources:
//!     - repository: registry.example.com/netdata/agent
//!   proxy: http://proxy.example.com:3128
//! ```

use crate::files::{read, trusted};
use nd_fetch::{Settings, Source};
use nd_release::Channel;
use serde::Deserialize;
use serde::de::{self, Deserializer};
use std::collections::BTreeSet;
use std::fmt::{self, Display};
use std::path::Path;
use std::time::Duration;

/// Where releases come from if the configuration names no source. A placeholder: nothing is published yet, and no name
/// that ends like this can exist.
const SOURCE: &str = "registry.invalid/netdata/agent";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Configuration {
    pub channel: Option<Channel>,
    /// Then no command changes the choice, and updates apply it.
    pub components: Option<BTreeSet<String>>,
    pub updates: Updates,
    pub user: Option<String>,
    pub window: Option<Window>,
    pub download: nd_fetch::Config,
}

impl Default for Configuration {
    fn default() -> Self {
        Configuration {
            channel: None,
            components: None,
            updates: Updates::On,
            user: None,
            window: None,
            download: nd_fetch::Config::default(),
        }
    }
}

/// Which releases the service installs by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Updates {
    Off,
    /// The newest one.
    On,
    /// The one with the version of the package, so whoever updates the package decides.
    Package,
}

impl<'de> Deserialize<'de> for Updates {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = Updates;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("true, false or 'package'")
            }

            fn visit_bool<E>(self, is_on: bool) -> Result<Updates, E> {
                Ok(if is_on { Updates::On } else { Updates::Off })
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Updates, E> {
                match text {
                    "package" => Ok(Updates::Package),
                    _ => Err(E::invalid_value(de::Unexpected::Str(text), &self)),
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// When unattended updates may start and install something.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    /// Without any, every day.
    #[serde(default)]
    pub days: BTreeSet<Day>,
    #[serde(default)]
    pub hours: Hours,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Day {
    Sun,
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
}

const DAYS: [Day; 7] = [
    Day::Sun,
    Day::Mon,
    Day::Tue,
    Day::Wed,
    Day::Thu,
    Day::Fri,
    Day::Sat,
];

/// From the first full hour to the second.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Hours(u32, u32);

impl Default for Hours {
    fn default() -> Self {
        Hours(0, 24)
    }
}

impl TryFrom<String> for Hours {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let hour = |text: &str| text.trim().parse().ok().filter(|hour| *hour <= 24);
        let hours = text
            .split_once('-')
            .and_then(|(from, to)| Some(Hours(hour(from)?, hour(to)?)));
        hours
            .filter(|Hours(from, to)| from != to && *from != 24)
            .ok_or_else(|| format!("'{text}' are not hours such as 2-5 or 22-4"))
    }
}

/// A time of the week on the clock on the wall.
#[derive(Clone, Copy, Debug)]
pub struct LocalTime {
    pub day: Day,
    /// Seconds since midnight.
    pub seconds: u32,
}

impl LocalTime {
    pub fn now() -> Self {
        // SAFETY: tm is plain data the call fills in. Nothing changes the environment, which it reads.
        let now = unsafe {
            let time = libc::time(std::ptr::null_mut());
            let mut now: libc::tm = std::mem::zeroed();
            libc::localtime_r(&time, &mut now);
            now
        };
        LocalTime {
            day: DAYS[now.tm_wday.rem_euclid(7) as usize],
            seconds: (now.tm_hour * 3600 + now.tm_min * 60 + now.tm_sec).unsigned_abs(),
        }
    }
}

impl Window {
    /// How much is left of it, if it is open.
    pub fn left(&self, now: LocalTime) -> Option<Duration> {
        const DAY: u32 = 24 * 3600;
        let Hours(from, to) = self.hours;
        let (from, to) = (from * 3600, to * 3600);
        let end = if to > from { to } else { to + DAY };
        let yesterday = DAYS[(now.day as usize + 6) % 7];
        [(now.day, now.seconds), (yesterday, now.seconds + DAY)]
            .into_iter()
            .filter(|(day, _)| self.days.is_empty() || self.days.contains(day))
            .find(|(_, time)| (from..end).contains(time))
            .map(|(_, time)| Duration::from_secs((end - time).into()))
    }
}

impl Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.days.is_empty() {
            f.write_str("every day")?;
        } else {
            let days: Vec<_> = self.days.iter().map(|day| format!("{day:?}")).collect();
            f.write_str(&days.join(", "))?;
        }
        let Hours(from, to) = self.hours;
        write!(f, " from {from}:00 to {to}:00")
    }
}

impl Configuration {
    /// A missing file is an empty one. One that others than root can change is refused, because it decides what root
    /// installs.
    pub fn load(path: &Path) -> Result<Self, String> {
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            _ => {}
        }
        let real = trusted(path)?;
        let data = read(&real)?.unwrap_or_default();
        let text = str::from_utf8(&data).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The user of the Agent. Something else in the file may be wrong, and the Agent has to run nevertheless: as another
    /// user it could not read its identity.
    pub fn user(path: &Path) -> Option<String> {
        let error = match Self::load(path) {
            Ok(configuration) => return configuration.user,
            Err(e) => e,
        };
        crate::log(&error);
        let data = read(&trusted(path).ok()?).ok()??;
        let text = String::from_utf8_lossy(&data);
        let line = text.lines().rfind(|line| line.starts_with("user:"))?;
        Self::parse(line).ok()?.user
    }

    /// What the downloader needs. Its files are read here, and nobody but root may be able to change them.
    pub fn downloads(&self) -> Result<Settings, String> {
        let mut config = self.download.clone();
        if config.sources.is_empty() {
            config.sources.push(Source {
                repository: SOURCE.parse().expect("the name is valid"),
                plain_http: false,
                token_service: None,
            });
        }
        let files = [&mut config.ca_file, &mut config.credentials_file];
        for path in files.into_iter().flatten() {
            *path = trusted(path)?;
        }
        Settings::load(&config).map_err(|e| format!("'download' in the configuration: {e}"))
    }

    fn parse(text: &str) -> Result<Self, String> {
        // A file with nothing but comments is null.
        let parsed: Option<Self> = serde_yaml::from_str(text).map_err(|e| e.to_string())?;
        Ok(parsed.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_missing_is_not_decided() {
        let missing = Path::new("/nonexistent/config.yaml");
        for configuration in ["", "# channel: stable\n", "---\n", "{}"]
            .map(Configuration::parse)
            .into_iter()
            .chain([Configuration::load(missing)])
        {
            let configuration = configuration.unwrap();
            assert_eq!(configuration.channel, None);
            assert_eq!(configuration.components, None);
            assert_eq!(configuration.window, None);
            assert_eq!(configuration.updates, Updates::On);
            assert_eq!(configuration.user, None);
            configuration.downloads().unwrap();
        }
        let full = "channel: nightly\ncomponents:\n  - go\n  - apps\nupdates: false\nuser: nd\n\
            window: {days: [sat, sun], hours: 22-4}\n\
            download: {sources: [{repository: r.example.com/x, plain_http: true}], proxy: 'http://p.example.com:3128', stall_timeout: 5}";
        let full = Configuration::parse(full).unwrap();
        let components = ["apps", "go"].map(String::from).into();
        assert_eq!(full.channel, Some(Channel::Nightly));
        assert_eq!(full.components, Some(components));
        assert_eq!(full.updates, Updates::Off);
        assert_eq!(full.user.as_deref(), Some("nd"));
        assert_eq!(full.window.unwrap().hours, Hours(22, 4));
        assert_eq!(full.download.stall_timeout, 5);
        let package = Configuration::parse("updates: package").unwrap();
        assert_eq!(package.updates, Updates::Package);
        // Only what every system has.
        let none = Configuration::parse("components: []").unwrap();
        assert_eq!(none.components, Some(BTreeSet::new()));
    }

    #[test]
    fn mistakes_are_explained() {
        for (text, expected) in [
            ("chanel: stable", "unknown field `chanel`"),
            ("channel: stabel", "unknown variant `stabel`"),
            ("channel: stable\nchannel: nightly", "duplicate"),
            ("components: go", "expected a sequence"),
            ("components: [[go]]", "expected a string"),
            ("channel: stable\ncomponents: [go", "line 2"),
            ("stable", "invalid type"),
            ("updates: sometimes", "expected true, false or 'package'"),
            ("updates: 1", "expected true, false or 'package'"),
            ("window: {days: [saturday]}", "unknown variant `saturday`"),
            ("window: {hours: 2}", "such as 2-5"),
            ("window: {hours: 2-2}", "such as 2-5"),
            ("window: {hours: 24-2}", "such as 2-5"),
            ("window: {hours: 2-25}", "such as 2-5"),
            ("download: {source: []}", "unknown field `source`"),
        ] {
            let error = Configuration::parse(text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn the_user_is_known_despite_a_mistake() {
        let dir = std::env::temp_dir().join(format!("nd-user-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.yaml");
        // Only root can write a file that is trusted, and these tests may run as somebody else.
        let expected = trusted(&dir).is_ok().then_some("nd");
        for text in [
            "user: nd",
            "chanel: x\nuser: nd",
            "user: nd\nupdates: [",
            "user: x\nuser: 'nd'\n",
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(Configuration::user(&path).as_deref(), expected, "{text}");
        }
        std::fs::write(&path, "updates: [").unwrap();
        assert_eq!(Configuration::user(&path), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_window_opens_and_closes() {
        let left = |window: &str, day: Day, hour: u32, minute: u32| {
            let window: Window = serde_yaml::from_str(window).unwrap();
            let seconds = hour * 3600 + minute * 60;
            let left = window.left(LocalTime { day, seconds });
            left.map(|left| left.as_secs() / 60)
        };
        let nights = "{days: [sat, sun], hours: 22-4}";
        for (window, day, hour, minute, expected) in [
            ("{hours: 2-5}", Day::Mon, 1, 59, None),
            ("{hours: 2-5}", Day::Mon, 2, 0, Some(180)),
            ("{hours: 2-5}", Day::Sun, 4, 59, Some(1)),
            ("{hours: 2-5}", Day::Mon, 5, 0, None),
            ("{days: [mon]}", Day::Mon, 23, 59, Some(1)),
            ("{days: [mon]}", Day::Tue, 0, 0, None),
            (nights, Day::Sat, 3, 0, None),
            (nights, Day::Sat, 22, 0, Some(360)),
            (nights, Day::Sun, 3, 0, Some(60)),
            // It began on Sunday.
            (nights, Day::Mon, 3, 59, Some(1)),
            (nights, Day::Mon, 4, 0, None),
            (nights, Day::Mon, 22, 0, None),
        ] {
            let found = left(window, day, hour, minute);
            assert_eq!(found, expected, "{window} {day:?} {hour}:{minute}");
        }
        let window: Window = serde_yaml::from_str(nights).unwrap();
        assert_eq!(window.to_string(), "Sun, Sat from 22:00 to 4:00");
        assert!(LocalTime::now().seconds < 86_401);
    }
}
