// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed reads and writes. A value that cannot be read as its type is replaced by the default, and a duration or
//! size of the file is respelled the official way.

use std::path::{Path, PathBuf};

use nd_text::option::boolean;
use nd_text::split::split;
use nd_text::{duration, size};

use super::Config;
use crate::{paths, system};

/// The three states of options that can be left to the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnDemand {
    No,
    Yes,
    /// Enabled when there is something to show.
    Auto,
}

impl OnDemand {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::No => "no",
            Self::Yes => "yes",
            Self::Auto => "auto",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "yes" | "true" | "on" => Some(Self::Yes),
            "no" | "false" | "off" => Some(Self::No),
            "auto" | "on demand" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// An integer, decimal or `0x` hex. What follows the digits is ignored, as files with trailing comments rely on it.
fn parse_number(value: &str) -> Option<i64> {
    let value = value.trim_start();
    let (negative, value) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let (radix, digits) = match value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        Some(hex) => (16, hex),
        None => (10, value),
    };
    let end = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    let number = i64::from_str_radix(digits.get(..end)?, radix).ok()?;
    Some(if negative { -number } else { number })
}

fn parse_double(value: &str) -> Option<f64> {
    let (number, used) = nd_text::number::str2ndd(value.as_bytes());
    (used > 0).then_some(number)
}

// the formatters fail only for unknown units, and these are known

fn seconds_text(value: i64) -> String {
    duration::format(value, "s", false).unwrap_or_default()
}

fn millis_text(value: i64) -> String {
    duration::format(value, "ms", false).unwrap_or_default()
}

fn bytes_text(value: u64) -> String {
    size::format(value, "B", true).unwrap_or_default()
}

fn mib_text(value: u64) -> String {
    size::format(value, "MiB", true).unwrap_or_default()
}

/// Negative durations read as positive ones.
fn parse_seconds(value: &str) -> Option<i64> {
    duration::parse_seconds(value).map(|s| i64::from(s).abs())
}

fn parse_millis(value: &str) -> Option<i64> {
    duration::parse(value, "ms", "ms").map(i64::saturating_abs)
}

fn parse_days(value: &str) -> Option<i64> {
    duration::parse(value, "d", "s").map(i64::saturating_abs)
}

fn parse_bytes(value: &str) -> Option<u64> {
    size::parse(value, "B").map(|p| p.value)
}

fn parse_mib(value: &str) -> Option<u64> {
    size::parse(value, "MiB").map(|p| p.value)
}

/// How one datatype is named, read and written.
struct Kind<T> {
    name: &'static str,
    parse: fn(&str) -> Option<T>,
    format: fn(T) -> String,
    /// Values of the file are rewritten as `format` spells them.
    respell: bool,
}

const NUMBER: Kind<i64> = Kind {
    name: "number (integer)",
    parse: parse_number,
    format: |v| v.to_string(),
    respell: false,
};
const DOUBLE: Kind<f64> = Kind {
    name: "number (double)",
    parse: parse_double,
    format: |v| format!("{v:.5}"),
    respell: false,
};
const SECONDS: Kind<i64> = Kind {
    name: "duration (seconds)",
    parse: parse_seconds,
    format: seconds_text,
    respell: true,
};
const MILLIS: Kind<i64> = Kind {
    name: "duration (ms)",
    parse: parse_millis,
    format: millis_text,
    respell: true,
};
const DAYS: Kind<i64> = Kind {
    name: "duration (days)",
    parse: parse_days,
    format: seconds_text,
    respell: true,
};
const BYTES: Kind<u64> = Kind {
    name: "size (bytes)",
    parse: parse_bytes,
    format: bytes_text,
    respell: true,
};
const MIB: Kind<u64> = Kind {
    name: "size (MiB)",
    parse: parse_mib,
    format: mib_text,
    respell: true,
};

impl Config {
    fn typed<T: Copy>(&self, section: &str, name: &str, default: T, kind: &Kind<T>) -> T {
        let default_text = (kind.format)(default);
        let value = self.read(section, name, &default_text, kind.name, |v| {
            kind.respell
                .then(|| (kind.parse)(v).map(kind.format))
                .flatten()
        });
        (kind.parse)(&value).unwrap_or_else(|| {
            tracing::error!(
                "config option '[{section}].{name} = {value}' is not a valid {}",
                kind.name
            );
            self.write(section, name, &default_text);
            default
        })
    }

    fn put<T>(&self, section: &str, name: &str, value: T, kind: &Kind<T>) {
        self.write(section, name, &(kind.format)(value));
    }

    pub fn get_bool(&self, section: &str, name: &str, default: bool) -> bool {
        let default = if default { "yes" } else { "no" };
        boolean(&self.read(section, name, default, "yes or no", |_| None))
    }

    pub fn set_bool(&self, section: &str, name: &str, value: bool) {
        self.write(section, name, if value { "yes" } else { "no" });
    }

    /// Anything unknown is the default.
    pub fn get_on_demand(&self, section: &str, name: &str, default: OnDemand) -> OnDemand {
        let value = self.read(section, name, default.as_str(), "yes, no, or auto", |_| {
            None
        });
        OnDemand::parse(&value).unwrap_or(default)
    }

    /// Decimal or `0x` hex: a leading 0 does not make a number octal.
    pub fn get_number(&self, section: &str, name: &str, default: i64) -> i64 {
        self.typed(section, name, default, &NUMBER)
    }

    /// [`Config::get_number`] brought into `min..=max`, writing the result back when it had to change.
    pub fn get_number_range(
        &self,
        section: &str,
        name: &str,
        default: i64,
        min: i64,
        max: i64,
    ) -> i64 {
        let value = self.get_number(section, name, default);
        let fitted = value.max(min).min(max);
        if fitted != value {
            tracing::error!(
                "CONFIG: out of range [{section}].{name} = {value}. Acceptable values: {min} to {max} inclusive. \
                 Setting it to {fitted}"
            );
            self.set_number(section, name, fitted);
        }
        fitted
    }

    pub fn set_number(&self, section: &str, name: &str, value: i64) {
        self.put(section, name, value, &NUMBER);
    }

    pub fn get_double(&self, section: &str, name: &str, default: f64) -> f64 {
        self.typed(section, name, default, &DOUBLE)
    }

    pub fn get_duration_seconds(&self, section: &str, name: &str, default: i64) -> i64 {
        self.typed(section, name, default, &SECONDS)
    }

    pub fn set_duration_seconds(&self, section: &str, name: &str, value: i64) {
        self.put(section, name, value, &SECONDS);
    }

    pub fn get_duration_ms(&self, section: &str, name: &str, default: i64) -> i64 {
        self.typed(section, name, default, &MILLIS)
    }

    pub fn set_duration_ms(&self, section: &str, name: &str, value: i64) {
        self.put(section, name, value, &MILLIS);
    }

    /// A duration whose bare numbers are days; default and result are in seconds.
    pub fn get_duration_days(&self, section: &str, name: &str, default_seconds: i64) -> i64 {
        self.typed(section, name, default_seconds, &DAYS)
    }

    pub fn get_size_bytes(&self, section: &str, name: &str, default: u64) -> u64 {
        self.typed(section, name, default, &BYTES)
    }

    pub fn get_size_mib(&self, section: &str, name: &str, default: u64) -> u64 {
        self.typed(section, name, default, &MIB)
    }

    pub fn set_size_mib(&self, section: &str, name: &str, value: u64) {
        self.put(section, name, value, &MIB);
    }

    /// A read of paths, the one place where those of a file become those of the system (`translate`, on Windows
    /// only). The generated file then shows the new form, and what the file had.
    fn paths(
        &self,
        section: &str,
        name: &str,
        default: &str,
        datatype: &'static str,
        translate: fn(&str, &str) -> String,
    ) -> String {
        let translated =
            |value: &str| system::install_prefix().map(|prefix| translate(value, prefix));
        let default = translated(default).unwrap_or_else(|| default.to_string());
        self.read(section, name, &default, datatype, translated)
    }

    /// A directory.
    pub fn get_path(&self, section: &str, name: &str, default: &Path) -> PathBuf {
        let default = default.to_string_lossy();
        self.paths(section, name, &default, "path", paths::to_windows)
            .into()
    }

    /// A file.
    pub fn get_filename(&self, section: &str, name: &str, default: &Path) -> PathBuf {
        let default = default.to_string_lossy();
        self.paths(section, name, &default, "filename", paths::to_windows)
            .into()
    }

    /// A file or directory that has no default: a missing option stays missing.
    pub fn lookup_path(&self, section: &str, name: &str) -> Option<PathBuf> {
        let value = self.lookup(section, name)?;
        Some(match system::install_prefix() {
            Some(prefix) => paths::to_windows(&value, prefix).into(),
            None => value.into(),
        })
    }

    /// A list like `PATH`, with the separator of the system.
    pub fn get_path_list(&self, section: &str, name: &str, default: &str) -> String {
        self.paths(section, name, default, "text", paths::list)
    }

    /// A list of quoted paths, of which at most `most` are taken.
    pub fn get_quoted_paths(
        &self,
        section: &str,
        name: &str,
        default: &str,
        most: usize,
    ) -> Vec<PathBuf> {
        let mut value = self
            .paths(section, name, default, "text", paths::quoted_list)
            .into_bytes();
        split(&mut value, system::QUOTED_PATHS, most)
            .into_iter()
            .map(|word| String::from_utf8_lossy(word).into_owned().into())
            .collect()
    }

    /// `[options@]output` of a log, whose output may be a file.
    pub fn get_log_output(&self, section: &str, name: &str, default: &str) -> String {
        self.paths(section, name, default, "text", paths::log_output)
    }
}
