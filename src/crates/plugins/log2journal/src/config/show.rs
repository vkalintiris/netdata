// SPDX-License-Identifier: GPL-3.0-or-later
//! `--show-config`: the configuration as a YAML file that gives the same configuration when it is read back.

use super::{Condition, Config, Injection};

/// A scalar that means itself without quotes.
fn is_plain(s: &str) -> bool {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-./ ".contains(c);
    s.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && !s.ends_with(' ')
        && s.chars().all(safe)
}

fn is_printable(c: char) -> bool {
    !c.is_control()
        && !matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{feff}' | '\u{fffe}' | '\u{ffff}'
        )
}

/// The lines of `s` as a block scalar, if one can hold it exactly.
fn block(s: &str, indent: usize) -> Option<String> {
    let body = s.strip_suffix('\n').unwrap_or(s);
    let fits = s.contains('\n')
        && !body.ends_with('\n')
        && !s.starts_with([' ', '\n'])
        && body.chars().all(|c| c == '\n' || is_printable(c));
    if !fits {
        return None;
    }

    // `|` keeps one newline at the end, `|-` none
    let mut out = String::from(if s.ends_with('\n') { "|" } else { "|-" });
    for line in body.split('\n') {
        out.push('\n');
        if !line.is_empty() {
            out.extend(std::iter::repeat_n(' ', indent));
            out.push_str(line);
        }
    }
    Some(out)
}

fn double_quoted(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if is_printable(c) => out.push(c),
            // all the others are below U+10000
            c => out.push_str(&format!("\\u{:04x}", u32::from(c))),
        }
    }
    out.push('"');
    out
}

/// `indent` is that of the line which the scalar starts on.
fn scalar(s: &str, indent: usize) -> String {
    if is_plain(s) {
        s.to_owned()
    } else if s.chars().all(is_printable) {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        block(s, indent + 2).unwrap_or_else(|| double_quoted(s))
    }
}

struct Writer(String);

impl Writer {
    fn line(&mut self, indent: usize, item: bool, text: &str) {
        self.0.extend(std::iter::repeat_n(' ', indent));
        if item {
            self.0.push_str("- ");
        }
        self.0.push_str(text);
        self.0.push('\n');
    }

    fn entry(&mut self, indent: usize, item: bool, key: &str, value: &str) {
        let inner = indent + if item { 2 } else { 0 };
        self.line(indent, item, &format!("{key}: {}", scalar(value, inner)));
    }

    fn blank(&mut self) {
        if !self.0.is_empty() {
            self.0.push('\n');
        }
    }

    fn injections(&mut self, indent: usize, list: &[Injection]) {
        self.line(indent, false, "inject:");
        for injection in list {
            self.entry(indent + 2, true, "key", &injection.key);
            self.entry(indent + 4, false, "value", injection.value.source());
        }
    }
}

pub fn yaml(config: &Config) -> String {
    let mut w = Writer(String::new());

    if let Some(pattern) = &config.pattern {
        w.entry(0, false, "pattern", pattern);
    }
    if let Some(prefix) = &config.prefix {
        w.blank();
        w.entry(0, false, "prefix", prefix);
    }
    if let Some(key) = &config.filename_key {
        w.blank();
        w.line(0, false, "filename:");
        w.entry(2, false, "key", key);
    }
    if config.include.is_some() || config.exclude.is_some() {
        w.blank();
        w.line(0, false, "filter:");
        for (name, filter) in [("include", &config.include), ("exclude", &config.exclude)] {
            if let Some(pattern) = filter {
                w.entry(2, false, name, pattern.source());
            }
        }
    }
    if !config.renames.is_empty() {
        w.blank();
        w.line(0, false, "rename:");
        for rename in &config.renames {
            w.entry(2, true, "new_key", &rename.new_key);
            w.entry(4, false, "old_key", &rename.old_key);
        }
    }
    if !config.injections.is_empty() {
        w.blank();
        w.injections(0, &config.injections);
    }
    if !config.rewrites.is_empty() {
        w.blank();
        w.line(0, false, "rewrite:");
        for rewrite in &config.rewrites {
            w.entry(2, true, "key", &rewrite.key);
            match &rewrite.condition {
                Condition::Matches(pattern) => w.entry(4, false, "match", pattern.source()),
                Condition::NonEmpty(template) => w.entry(4, false, "not_empty", template.source()),
                Condition::Always => {}
            }
            w.entry(4, false, "value", rewrite.value.source());
            if rewrite.inject {
                w.entry(4, false, "inject", "yes");
            }
            if !rewrite.stop {
                w.entry(4, false, "stop", "no");
            }
        }
    }
    if config.unmatched_key.is_some() || !config.unmatched_injections.is_empty() {
        w.blank();
        w.line(0, false, "unmatched:");
        if let Some(key) = &config.unmatched_key {
            w.entry(2, false, "key", key);
        }
        if !config.unmatched_injections.is_empty() {
            w.blank();
            w.injections(2, &config.unmatched_injections);
        }
    }

    w.0
}

#[cfg(test)]
mod tests {
    use super::super::yaml::{self, Node};
    use super::*;

    #[test]
    fn every_value_reads_back_as_itself() {
        let values = [
            "",
            " ",
            "a",
            "6",
            "yes",
            "null",
            "~",
            "nginx-log",
            "with space",
            " lead",
            "trail ",
            "#x",
            "- x",
            "a: b",
            "a #b",
            "Bob's host",
            "'",
            "\"",
            "\\",
            "${A}",
            "[x]",
            "{",
            "*",
            "&a",
            "!t",
            "|",
            ">",
            "%",
            "@",
            "`",
            "?",
            "---",
            "...",
            "a\nb",
            "a\nb\n",
            "a\n\nb",
            "a\n\n",
            "\na",
            " a\nb",
            "a \nb  \n",
            "a\n  b\n",
            "a\n \nb",
            "tab\there",
            "a\n\tb",
            "cr\r\n",
            "\u{fffe}\u{ffff}",
            "bell\u{7}",
            "del\u{7f}",
            "\u{85}",
            "\u{2028}",
            "\u{feff}",
            "Καλημέρα 🚀",
        ];
        for value in values {
            let mut config = Config::default();
            config.add_injection("K", value, false).unwrap();
            config.add_injection("LAST", "x", false).unwrap();
            let text = yaml(&config);
            let doc = yaml::parse(&text).unwrap().unwrap();
            let Some(Node::List(items)) = doc.get("inject") else {
                panic!("no list in {text:?}");
            };
            let read: Vec<_> = items.iter().map(|i| i.get("value")).collect();
            assert_eq!(
                read,
                [
                    Some(&Node::Scalar(value.to_owned())),
                    Some(&Node::Scalar("x".to_owned()))
                ],
                "{text:?}"
            );
        }
    }
}
