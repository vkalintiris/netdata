// SPDX-License-Identifier: GPL-3.0-or-later
//! The switches. Their letters have no case, the last of a repeated one counts, one at the end with
//! no value is ignored, and so is all else: the installer and old scripts rely on a lenient reading.

use std::ffi::OsString;

use crate::conf::Settings;

#[derive(Default)]
pub struct Arguments {
    token: Option<OsString>,
    rooms: Option<OsString>,
    proxy: Option<OsString>,
    url: Option<OsString>,
    insecure: Option<OsString>,
    /// Taken as it is: a path may begin or end with spaces.
    pub file: Option<OsString>,
}

impl Arguments {
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Self {
        let mut found = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let Some(switch) = arg.to_str() else {
                continue;
            };
            let slot = match switch.to_ascii_uppercase().as_str() {
                "/T" => &mut found.token,
                "/R" => &mut found.rooms,
                "/P" => &mut found.proxy,
                "/U" => &mut found.url,
                "/I" => &mut found.insecure,
                "/F" => &mut found.file,
                _ => continue,
            };
            // whatever follows is the value, even if it looks like a switch
            if let Some(value) = args.next() {
                *slot = Some(value);
            }
        }
        found
    }

    /// `None` without a token, or when a value cannot be written into the file.
    pub fn settings(&self) -> Option<Settings> {
        let settings = Settings {
            token: value(&self.token)?,
            rooms: value(&self.rooms)?,
            proxy: value(&self.proxy)?,
            url: value(&self.url)?,
            insecure: self
                .insecure
                .as_ref()
                .and_then(|v| v.to_str())
                .is_some_and(is_nonzero_number),
        };
        (!settings.token.is_empty()).then_some(settings)
    }
}

/// Without the spaces that come with pasted text; empty when not given. `None` for what is not
/// Unicode, and for a line break, which would add options to the file.
fn value(argument: &Option<OsString>) -> Option<String> {
    let Some(argument) = argument else {
        return Some(String::new());
    };
    let value = argument.to_str()?.trim();
    (!value.contains(['\n', '\r', '\0'])).then(|| value.to_string())
}

/// The number at the start of the text is not zero; the installer passes `1` or nothing.
fn is_nonzero_number(text: &str) -> bool {
    let text = text.trim_start();
    text.strip_prefix(['+', '-'])
        .unwrap_or(text)
        .chars()
        .take_while(char::is_ascii_digit)
        .any(|digit| digit != '0')
}
