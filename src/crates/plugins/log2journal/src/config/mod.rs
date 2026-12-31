// SPDX-License-Identifier: GPL-3.0-or-later
//! What the user asked for, from the command line and YAML files, in the order in which they were given. Single
//! settings are replaced by later ones; rules are added to the earlier ones.

pub mod file;
pub mod show;
mod yaml;

use crate::pattern::Pattern;
use crate::report::report;
use crate::template::Template;

/// The most rules of one kind.
pub const MAX_RULES: usize = 512;

pub struct Injection {
    pub key: String,
    pub value: Template,
}

pub struct Rename {
    pub new_key: String,
    pub old_key: String,
}

pub enum Condition {
    Always,
    /// The value of the key matches.
    Matches(Pattern),
    /// The template gives some text.
    NonEmpty(Template),
}

pub struct Rewrite {
    pub key: String,
    pub condition: Condition,
    pub value: Template,
    /// Apply also to a key that the line does not have.
    pub inject: bool,
    /// Whether a match ends the rules of this key.
    pub stop: bool,
}

/// How a rewrite rule was written, before it is checked.
pub struct RewriteSpec<'a> {
    pub key: &'a str,
    pub matches: Option<&'a str>,
    pub non_empty: Option<&'a str>,
    pub value: &'a str,
    pub inject: bool,
    pub stop: bool,
}

#[derive(Default)]
pub struct Config {
    /// `--show-config`
    pub show: bool,
    pub pattern: Option<String>,
    pub prefix: Option<String>,
    pub filename_key: Option<String>,
    pub unmatched_key: Option<String>,
    pub include: Option<Pattern>,
    pub exclude: Option<Pattern>,
    pub injections: Vec<Injection>,
    pub unmatched_injections: Vec<Injection>,
    pub renames: Vec<Rename>,
    pub rewrites: Vec<Rewrite>,
}

fn not_empty(what: &str, value: &str) -> Result<String, String> {
    if value.is_empty() {
        return Err(format!("{what} cannot be empty."));
    }
    Ok(value.to_owned())
}

fn room(used: usize, what: &str) -> Result<(), String> {
    if used >= MAX_RULES {
        return Err(format!(
            "Error: too many {what}. You can have up to {MAX_RULES}."
        ));
    }
    Ok(())
}

impl Config {
    pub fn set_pattern(&mut self, pattern: &str) -> Result<(), String> {
        self.pattern = Some(not_empty("pattern", pattern)?);
        Ok(())
    }

    pub fn set_prefix(&mut self, prefix: &str) -> Result<(), String> {
        self.prefix = Some(not_empty("prefix", prefix)?);
        Ok(())
    }

    pub fn set_filename_key(&mut self, key: &str) -> Result<(), String> {
        self.filename_key = Some(not_empty("filename key", key)?);
        Ok(())
    }

    pub fn set_unmatched_key(&mut self, key: &str) {
        self.unmatched_key = (!key.is_empty()).then(|| key.to_owned());
    }

    pub fn set_include(&mut self, pattern: &str) -> Result<(), String> {
        set_filter(&mut self.include, "include", pattern)
    }

    pub fn set_exclude(&mut self, pattern: &str) -> Result<(), String> {
        set_filter(&mut self.exclude, "exclude", pattern)
    }

    pub fn add_injection(&mut self, key: &str, value: &str, unmatched: bool) -> Result<(), String> {
        let list = if unmatched {
            &mut self.unmatched_injections
        } else {
            &mut self.injections
        };
        room(list.len(), "injections")?;
        // journald's limits; it is the journal that cuts, not this program
        if key.len() > 64 {
            report(format_args!(
                "WARNING: injection key '{key}' is too long for journal. Will be truncated."
            ));
        }
        if value.len() > 48 * 1024 {
            report(format_args!(
                "WARNING: injection value of key '{key}' is too long for journal. Will be truncated."
            ));
        }
        list.push(Injection {
            key: key.to_owned(),
            value: Template::parse(value)?,
        });
        Ok(())
    }

    pub fn add_rename(&mut self, new_key: &str, old_key: &str) -> Result<(), String> {
        room(self.renames.len(), "renames")?;
        self.renames.push(Rename {
            new_key: new_key.to_owned(),
            old_key: old_key.to_owned(),
        });
        Ok(())
    }

    /// `matches` wins over `non_empty` when both are given.
    pub fn add_rewrite(&mut self, spec: RewriteSpec) -> Result<(), String> {
        room(self.rewrites.len(), "rewrites")?;
        let missing = || {
            format!(
                "Error: rewrite for key '{}' does not specify a search pattern.",
                spec.key
            )
        };
        let condition = match (spec.matches, spec.non_empty) {
            (Some(""), _) | (None, Some("")) => return Err(missing()),
            (Some(source), _) => Condition::Matches(
                Pattern::new(source)
                    .map_err(|e| format!("Error: rewrite for key '{}': {e}", spec.key))?,
            ),
            (None, Some(source)) => Condition::NonEmpty(Template::parse(source)?),
            (None, None) => Condition::Always,
        };
        self.rewrites.push(Rewrite {
            key: spec.key.to_owned(),
            condition,
            value: Template::parse(spec.value)?,
            inject: spec.inject,
            stop: spec.stop,
        });
        Ok(())
    }
}

fn set_filter(slot: &mut Option<Pattern>, which: &str, source: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("FILTER: there is already an {which} filter set"));
    }
    *slot = Some(Pattern::new(source).map_err(|e| format!("FILTER {which}: failed: {e}"))?);
    Ok(())
}
