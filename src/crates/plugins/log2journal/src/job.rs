// SPDX-License-Identifier: GPL-3.0-or-later
//! What happens to each line: its fields are extracted, the file name and the injections are added, the rewrite
//! rules run over them, and the entry is written.

use crate::config::{Condition, Config, Injection};
use crate::extract::Extractor;
use crate::fields::{FieldId, Fields, write_field};
use crate::input::Lines;
use crate::pattern::Pattern;
use crate::template::{Part, Template};
use std::io::{self, Read, Write};

/// Entries are written when this much has gathered, or before waiting for input.
const OUTPUT_BLOCK: usize = 64 * 1024;
/// The variable that stands for the whole line.
const LINE: &str = "LINE";

/// A part of a template, with the field or the groups that a name stands for.
enum Piece {
    Text(Vec<u8>),
    Line,
    Field(FieldId),
    /// Named groups of the pattern of the rule, over the value of the key of the rule.
    Groups(Vec<usize>),
}

fn compile(template: &Template, groups: &[Option<String>], fields: &mut Fields) -> Vec<Piece> {
    template
        .parts()
        .iter()
        .map(|part| match part {
            Part::Text(text) => Piece::Text(text.clone().into_bytes()),
            Part::Variable(name) => {
                let named: Vec<usize> = groups
                    .iter()
                    .enumerate()
                    .filter_map(|(i, group)| (group.as_deref() == Some(name)).then_some(i))
                    .collect();
                if !named.is_empty() {
                    Piece::Groups(named)
                } else if name == LINE {
                    Piece::Line
                } else {
                    Piece::Field(fields.id(name.as_bytes()))
                }
            }
        })
        .collect()
}

/// `subject` and `pattern` are those of the last match, for [`Piece::Groups`].
fn evaluate(
    out: &mut Vec<u8>,
    pieces: &[Piece],
    line: &[u8],
    fields: &Fields,
    matched: Option<(&Pattern, FieldId)>,
) {
    out.clear();
    for piece in pieces {
        let bytes = match piece {
            Piece::Text(text) => text,
            Piece::Line => line,
            Piece::Field(id) => fields.value(*id),
            Piece::Groups(groups) => matched
                .and_then(|(pattern, key)| {
                    let subject = fields.value(key);
                    groups.iter().find_map(|&g| pattern.group(subject, g))
                })
                .unwrap_or_default(),
        };
        out.extend_from_slice(bytes);
    }
}

struct Injected {
    field: FieldId,
    value: Vec<Piece>,
    /// Added to lines that do not match too.
    on_unmatched: bool,
}

enum When {
    Always,
    Matches(Pattern),
    NonEmpty(Vec<Piece>),
}

struct Rule {
    field: FieldId,
    when: When,
    value: Vec<Piece>,
    inject: bool,
    stop: bool,
}

/// The file that the lines come from, as `tail` says it when it follows several.
#[derive(Default)]
struct FileName {
    field: Option<FieldId>,
    current: Vec<u8>,
    after_empty_line: bool,
}

impl FileName {
    /// Whether the line belongs to `tail` and not to the log: an empty line, or `==> name <==` after one.
    fn takes(&mut self, line: &[u8]) -> bool {
        if line.is_empty() {
            self.after_empty_line = true;
            return true;
        }
        if self.after_empty_line
            && let Some(rest) = line.strip_prefix(b"==> ")
            && let Some(end) = memchr::memmem::find(rest, b" <==")
        {
            let name = rest.get(..end).unwrap_or_default();
            let from = name.iter().position(|&c| c != b' ').unwrap_or(name.len());
            self.current.clear();
            self.current
                .extend_from_slice(name.get(from..).unwrap_or_default());
            return true;
        }
        self.after_empty_line = false;
        false
    }
}

struct Pipeline {
    fields: Fields,
    extractor: Extractor,
    file_name: FileName,
    injections: Vec<Injected>,
    unmatched_injections: Vec<Injected>,
    unmatched_key: Option<Vec<u8>>,
    rules: Vec<Rule>,
    /// Where a value is built, since it may use the one it replaces.
    scratch: Vec<u8>,
}

fn injected(list: &[Injection], fields: &mut Fields) -> Vec<Injected> {
    list.iter()
        .map(|injection| Injected {
            field: fields.id(injection.key.as_bytes()),
            value: compile(&injection.value, &[], fields),
            on_unmatched: true,
        })
        .collect()
}

impl Pipeline {
    fn new(config: Config) -> Result<Self, String> {
        let mut fields = Fields::new(&config.renames, config.include, config.exclude);
        let pattern = config.pattern.as_deref().unwrap_or_default();
        let prefix = config.prefix.as_deref().unwrap_or_default();
        let extractor = Extractor::new(pattern, prefix, &mut fields)?;

        let file_name = FileName {
            field: config.filename_key.map(|key| fields.id(key.as_bytes())),
            ..FileName::default()
        };

        let mut injections = injected(&config.injections, &mut fields);
        let unmatched_injections = injected(&config.unmatched_injections, &mut fields);
        // a key that unmatched lines have their own value for is not injected into them
        for injection in &mut injections {
            injection.on_unmatched = !unmatched_injections
                .iter()
                .any(|u| u.field == injection.field);
        }

        let rules = config
            .rewrites
            .into_iter()
            .map(|rewrite| {
                let field = fields.id(rewrite.key.as_bytes());
                let groups = match &rewrite.condition {
                    Condition::Matches(pattern) => pattern.group_names(),
                    _ => &[],
                };
                let value = compile(&rewrite.value, groups, &mut fields);
                let when = match rewrite.condition {
                    Condition::Always => When::Always,
                    Condition::Matches(pattern) => When::Matches(pattern),
                    Condition::NonEmpty(template) => {
                        When::NonEmpty(compile(&template, &[], &mut fields))
                    }
                };
                Rule {
                    field,
                    when,
                    value,
                    inject: rewrite.inject,
                    stop: rewrite.stop,
                }
            })
            .collect();

        Ok(Self {
            fields,
            extractor,
            file_name,
            injections,
            unmatched_injections,
            unmatched_key: config.unmatched_key.map(String::into_bytes),
            rules,
            scratch: Vec::new(),
        })
    }

    /// Appends the entry of a trimmed line to `out`, if it gives one.
    fn process(&mut self, line: &[u8], out: &mut Vec<u8>) {
        if self.file_name.takes(line) {
            return;
        }

        let matched = match self.extractor.extract(line, &mut self.fields) {
            Ok(()) => true,
            Err(why) => {
                eprintln!("{why}");
                let Some(key) = &self.unmatched_key else {
                    self.fields.clear();
                    return;
                };
                let mut message = b"Parsing error on: ".to_vec();
                message.extend_from_slice(line);
                write_field(out, key, &message);
                for injection in &self.unmatched_injections {
                    inject(injection, line, &mut self.fields, &mut self.scratch);
                }
                false
            }
        };

        if let Some(field) = self.file_name.field
            && !self.file_name.current.is_empty()
        {
            self.fields.set_from_line(field, &self.file_name.current);
        }
        for injection in &self.injections {
            if matched || injection.on_unmatched {
                inject(injection, line, &mut self.fields, &mut self.scratch);
            }
        }
        self.rewrite(line);
        self.fields.write(out);
        out.push(b'\n');
    }

    fn rewrite(&mut self, line: &[u8]) {
        let Self {
            rules,
            fields,
            scratch,
            ..
        } = self;
        for rule in rules {
            let field = rule.field;
            if (!rule.inject && !fields.is_present(field)) || fields.is_rewritten(field) {
                continue;
            }
            let matched = match &mut rule.when {
                When::Always => None,
                When::Matches(pattern) => {
                    if !pattern.matches(fields.value(field)) {
                        continue;
                    }
                    Some((&*pattern, field))
                }
                When::NonEmpty(pieces) => {
                    evaluate(scratch, pieces, line, fields, None);
                    if scratch.is_empty() {
                        continue;
                    }
                    None
                }
            };
            evaluate(scratch, &rule.value, line, fields, matched);
            fields.swap_value(field, scratch);
            if rule.stop {
                fields.set_rewritten(field);
            }
        }
    }
}

fn inject(injection: &Injected, line: &[u8], fields: &mut Fields, scratch: &mut Vec<u8>) {
    evaluate(scratch, &injection.value, line, fields, None);
    fields.swap_value(injection.field, scratch);
}

/// A line without the spaces around it, up to its first NUL.
fn trim(line: &[u8]) -> &[u8] {
    let line = match memchr::memchr(0, line) {
        Some(nul) => line.get(..nul).unwrap_or_default(),
        None => line,
    };
    let is_text = |c: &u8| !(c.is_ascii_whitespace() || *c == 0x0b);
    match (
        line.iter().position(is_text),
        line.iter().rposition(is_text),
    ) {
        (Some(from), Some(to)) => line.get(from..=to).unwrap_or_default(),
        _ => &[],
    }
}

pub struct Job {
    pipeline: Pipeline,
}

impl Job {
    /// Fails when the pattern of the lines does not compile.
    pub fn new(config: Config) -> Result<Self, String> {
        Ok(Self {
            pipeline: Pipeline::new(config)?,
        })
    }

    pub fn run(&mut self, input: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
        let mut lines = Lines::new();
        let mut out = Vec::with_capacity(2 * OUTPUT_BLOCK);
        let write = |out: &mut Vec<u8>, output: &mut dyn Write| -> io::Result<()> {
            output.write_all(out)?;
            out.clear();
            output.flush()
        };
        loop {
            while let Some(line) = lines.next_buffered() {
                self.pipeline.process(trim(line), &mut out);
                if out.len() >= OUTPUT_BLOCK {
                    write(&mut out, output)?;
                }
            }
            // nothing waits in the program while it waits for the log
            if !out.is_empty() {
                write(&mut out, output)?;
            }
            if !lines.fill(input)? {
                return Ok(());
            }
        }
    }
}
