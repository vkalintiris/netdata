// SPDX-License-Identifier: GPL-3.0-or-later
//! The command that tells people of an alert. It runs `alarm-notify.sh`, or a script of the user: scripts depend on the number
//! and the order of the arguments, and on how each is written.

use std::borrow::Cow;
use std::fmt::Display;
use std::io::Write;

/// The space for one argument of the script, with its final zero.
pub const ARGUMENT_SIZE: usize = 8191;

/// The longest command to edit an alert, with a final zero.
const EDIT_SIZE: usize = 4096;

/// The shell and its arguments, in their order.
#[derive(Debug, Clone, Copy)]
pub struct Command<'a> {
    pub script: &'a [u8],
    pub recipient: &'a [u8],
    pub registry_hostname: &'a [u8],
    pub entry: u32,
    pub alert: u32,
    pub event: u32,
    pub when: u32,
    pub name: &'a [u8],
    pub chart: &'a [u8],
    pub status: &'a [u8],
    pub old_status: &'a [u8],
    pub value: f64,
    pub old_value: f64,
    pub source: &'a [u8],
    pub duration: u32,
    pub raised_for: u32,
    pub units: &'a [u8],
    pub info: &'a [u8],
    pub value_text: &'a [u8],
    pub old_value_text: &'a [u8],
    pub expression: &'a [u8],
    /// The values in the expression, or why it has no value.
    pub details: &'a [u8],
    pub warning_count: u32,
    pub critical_count: u32,
    pub warnings: &'a [u8],
    pub criticals: &'a [u8],
    pub class: &'a [u8],
    pub edit: &'a [u8],
    pub machine_guid: &'a [u8],
    pub transition: &'a [u8],
    pub summary: &'a [u8],
    pub context: &'a [u8],
    pub component: &'a [u8],
    pub kind: &'a [u8],
}

impl Command<'_> {
    /// Nothing when a text is too long for an argument. Those that only explain are cut: better than no message.
    pub fn line(&self) -> Option<Vec<u8>> {
        let mut line = Line(b"exec".to_vec());
        line.text(self.script)?;
        line.text(self.recipient)?;
        line.text(self.registry_hostname)?;
        line.number(self.entry);
        line.number(self.alert);
        line.number(self.event);
        line.number(self.when);
        line.text(self.name)?;
        line.text(self.chart)?;
        line.text(self.status)?;
        line.text(self.old_status)?;
        line.value(self.value);
        line.value(self.old_value);
        line.text(self.source)?;
        line.number(self.duration);
        line.number(self.raised_for);
        line.text(self.units)?;
        line.cut(self.info)?;
        line.value_text(self.value_text)?;
        line.value_text(self.old_value_text)?;
        line.cut(self.expression)?;
        line.cut(self.details)?;
        line.number(self.warning_count);
        line.number(self.critical_count);
        line.text(self.warnings)?;
        line.text(self.criticals)?;
        line.text(self.class)?;
        line.text(self.edit)?;
        line.text(self.machine_guid)?;
        line.text(self.transition)?;
        line.cut(self.summary)?;
        line.text(self.context)?;
        line.text(self.component)?;
        line.text(self.kind)?;
        // Nobody reads what it prints. Into a closed pipe a signal would end it at its first line, in the middle of its work.
        line.0.extend_from_slice(b" >/dev/null");
        Some(line.0)
    }
}

/// A text for an argument of the script, which writes it into JSON as it is: a quote or a backslash would break the message.
pub fn fitted(text: &[u8]) -> Vec<u8> {
    let text = text.split(|byte| *byte == 0).next().unwrap_or_default();
    let bytes = text.iter().map(|byte| match byte {
        b'"' => b'\'',
        b'\\' => b'/',
        byte => *byte,
    });
    let mut fitted: Vec<u8> = bytes.collect();
    fitted.truncate(fitting(&fitted));
    fitted
}

/// How much of a text fits into an argument, up to the end of a letter.
fn fitting(text: &[u8]) -> usize {
    let (mut used, mut end) = (0, 0);
    for (at, byte) in text.iter().enumerate() {
        used += if matches!(byte, b'\'' | b'`') { 4 } else { 1 };
        if used >= ARGUMENT_SIZE {
            return end;
        }
        let is_inside = |next: &u8| next & 0xC0 == 0x80;
        if !text.get(at + 1).is_some_and(is_inside) {
            end = at + 1;
        }
    }
    text.len()
}

/// The script must not take a text for an option.
fn without_dashes(text: &[u8]) -> &[u8] {
    let dashes = text.iter().take_while(|byte| **byte == b'-').count();
    &text[dashes..]
}

struct Line(Vec<u8>);

impl Line {
    fn text(&mut self, text: &[u8]) -> Option<()> {
        self.quoted(without_dashes(text))
    }

    fn cut(&mut self, text: &[u8]) -> Option<()> {
        let text = without_dashes(text);
        self.quoted(&text[..fitting(text)])
    }

    /// A number and its unit. No option looks like a negative number.
    fn value_text(&mut self, text: &[u8]) -> Option<()> {
        match text {
            [b'-', b'0'..=b'9' | b'i', ..] => self.quoted(text),
            _ => self.text(text),
        }
    }

    fn quoted(&mut self, text: &[u8]) -> Option<()> {
        self.0.extend_from_slice(b" '");
        let start = self.0.len();
        for byte in text {
            match byte {
                b'\'' | b'`' => self.0.extend_from_slice(br"'\''"),
                b'$' => self.0.push(b'_'),
                byte if byte.is_ascii_control() => self.0.push(b'_'),
                byte => self.0.push(*byte),
            }
        }
        let is_short = self.0.len() - start < ARGUMENT_SIZE;
        self.0.push(b'\'');
        is_short.then_some(())
    }

    fn number(&mut self, number: impl Display) {
        // writing to memory cannot fail
        let _ = write!(self.0, " '{number}'");
    }

    fn value(&mut self, value: f64) {
        self.number(as_c_prints(value, 0));
    }
}

/// The text of `%.*f`.
pub fn as_c_prints(value: f64, decimals: usize) -> String {
    match (value.is_nan(), value.is_sign_negative()) {
        (true, true) => "-nan".into(),
        (true, false) => "nan".into(),
        _ => format!("{value:.decimals$}"),
    }
}

/// The command with which a user edits an alert, from its source: `line=N,file=PATH`, or `N@PATH` of older Agents. Empty when it
/// is neither, for example for an alert of the dashboard.
pub fn edit_command(source: &[u8], user_directory: &[u8], registry_hostname: &[u8]) -> Vec<u8> {
    let source = with_slashes(source);
    let source = &*source;
    let Some((line, file)) = line_and_file(source) else {
        return Vec::new();
    };
    // the files can be in directories below
    let place = |part| position(source, part).map(|at| source[at + 1..].to_vec());
    let file = place(b"/alerts.d/")
        .or_else(|| place(b"/health.d/"))
        .unwrap_or_else(|| [b"health.d/", file].concat());
    edit_line(&file, line, user_directory, registry_hostname)
}

/// The command with which a user edits a line of a file below their directory.
pub fn edit_line(
    file: &[u8],
    line: &[u8],
    user_directory: &[u8],
    registry_hostname: &[u8],
) -> Vec<u8> {
    let mut command = [
        b"sudo ",
        user_directory,
        b"/edit-config ",
        file,
        b"=",
        line,
        b"=",
        registry_hostname,
    ]
    .concat();
    command.truncate(EDIT_SIZE - 1);
    command
}

/// A path of Windows can start it: a drive or a share.
fn is_of_windows(path: &[u8]) -> bool {
    matches!(path, [letter, b':', ..] if letter.is_ascii_alphabetic()) || path.starts_with(br"\\")
}

/// A source with a path of Windows, in the form in which its parts are looked for.
fn with_slashes(source: &[u8]) -> Cow<'_, [u8]> {
    let path = position(source, b"file=").map(|at| &source[at + b"file=".len()..]);
    if !path.is_some_and(is_of_windows) {
        return source.into();
    }
    let slash = |c: &u8| if *c == b'\\' { b'/' } else { *c };
    source.iter().map(slash).collect::<Vec<_>>().into()
}

fn line_and_file(source: &[u8]) -> Option<(&[u8], &[u8])> {
    let last_slash = |text: &[u8]| text.iter().rposition(|byte| *byte == b'/');
    if let Some(at) = position(source, b"@").filter(|_| !source.starts_with(b"line=")) {
        let slash = last_slash(source)?;
        let end = if slash < at { at } else { source.len() };
        return Some((&source[..at], &source[slash + 1..end]));
    }
    let number = position(source, b"line=")? + b"line=".len();
    let path = position(source, b"file=")? + b"file=".len();
    if !source[path..].starts_with(b"/") && !is_of_windows(&source[path..]) {
        return None;
    }
    let slash = path + last_slash(&source[path..])?;
    let Some(length) = position(&source[number..], b",") else {
        return Some((source, &source[slash + 1..]));
    };
    let comma = number + length;
    let end = if slash < comma { comma } else { source.len() };
    Some((&source[number..comma], &source[slash + 1..end]))
}

fn position(text: &[u8], part: &[u8]) -> Option<usize> {
    text.windows(part.len()).position(|window| window == part)
}

#[cfg(test)]
mod tests;
