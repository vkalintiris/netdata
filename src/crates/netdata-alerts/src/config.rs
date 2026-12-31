// SPDX-License-Identifier: GPL-3.0-or-later
//! What the user changed on the dashboard, on top of the rule files. The Agent's dynamic configuration stores it and gives it back
//! at each load. A change waits here for the next run of the rules, so nobody who makes one waits for a run.
use crate::{
    files::Files,
    form::{self, Edit},
    trial::Trial,
};
use netdata_alert_rules::{
    engine::{Engine, Saved},
    file::{File, Group, Rule},
    settings::{Override, Overrides, Settings},
};
use netdata_health::page::{ACCEPTED_BUT_OFF, OK, Origin, REFUSED, UNKNOWN};
use netdata_promql_engine::EngineOptions;
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, MutexGuard, PoisonError},
};

/// As in Prometheus, for a group without an interval.
pub(crate) const DEFAULT_INTERVAL_MS: i64 = 60_000;

static CONFIG: Mutex<Config> = Mutex::new(Config::new());

pub(crate) fn lock() -> MutexGuard<'static, Config> {
    CONFIG.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Config {
    options: Option<EngineOptions>,
    /// Those of the files, by the name of the alert.
    rules: BTreeMap<String, Vec<Found>>,
    /// Those of the files.
    overrides: Vec<Override>,
    edits: BTreeMap<String, Edit>,
    /// Alerts that are switched off as a whole.
    off: BTreeSet<String>,
    /// Alerts of files that were set back. The Agent forgets each of them, and has to hear of it again.
    unlisted: BTreeSet<String>,
    /// Another one after each change.
    version: u64,
}

struct Found {
    path: String,
    /// How often the rule runs.
    every_ms: i64,
    is_stock: bool,
    rule: Rule,
}

/// An alert of a file, for the Agent.
pub(crate) struct Listed {
    pub(crate) name: String,
    pub(crate) source: String,
    pub(crate) origin: Origin,
}

/// What the engine needs of the changes.
#[derive(Default)]
pub(crate) struct Changes {
    pub(crate) version: u64,
    /// The rules that are in no file, each in a group with its name.
    pub(crate) rules: Option<File>,
    pub(crate) overrides: Vec<Override>,
    pub(crate) off: BTreeSet<String>,
}

pub(crate) enum Command<'a> {
    Schema,
    Get,
    /// Takes the JSON of the form. `is_new`: the Agent did not know it before, and it comes from a person.
    Change {
        json: &'a str,
        is_new: bool,
        /// Somebody has switched it off already, with all others.
        is_off: bool,
    },
    Remove {
        /// All alerts are switched off.
        are_all_off: bool,
    },
    Enable,
    Disable,
    /// Whether the alert is on, as the answer to a change says it.
    State,
    /// The same as [`Command::Change`], as a text for a file.
    ToFile(&'a str),
}

/// The answer is a schema, a form, a file, or a message for people.
pub(crate) type Answer = (u16, String);

/// What an id of the dynamic configuration cannot have, or what has another meaning there.
const SPECIAL: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'\'')
    .add(b'"')
    .add(b'\\')
    .add(b':')
    .add(b'%');

/// The name as the last part of an id.
pub(crate) fn to_id(name: &str) -> String {
    utf8_percent_encode(name, SPECIAL).to_string()
}

/// The way back. A `%` that begins no code is one.
pub(crate) fn from_id(id: &str) -> String {
    percent_decode_str(id).decode_utf8_lossy().into_owned()
}

fn every_ms(group: &Group, rule: &Rule) -> i64 {
    let own = rule.every_ms.or(group.interval_ms);
    own.unwrap_or(DEFAULT_INTERVAL_MS)
}

fn refused(problem: impl Into<String>) -> Answer {
    (REFUSED, problem.into())
}

impl Config {
    const fn new() -> Self {
        Self {
            options: None,
            rules: BTreeMap::new(),
            overrides: Vec::new(),
            edits: BTreeMap::new(),
            off: BTreeSet::new(),
            unlisted: BTreeSet::new(),
            version: 0,
        }
    }

    /// Takes the rules of the files. Returns the names that are gone.
    pub(crate) fn set_files(&mut self, files: &Files, options: EngineOptions) -> Vec<String> {
        self.options = Some(options);
        self.overrides = files.overrides().cloned().collect();
        let before = std::mem::take(&mut self.rules);
        for (path, is_stock, group, rule) in files.all_rules() {
            let found = Found {
                path: path.display().to_string(),
                every_ms: every_ms(group, rule),
                is_stock,
                rule: rule.clone(),
            };
            let rules = self.rules.entry(rule.name.clone()).or_default();
            rules.push(found);
        }
        self.edits
            .retain(|name, edit| edit.rule.is_some() || self.rules.contains_key(name));
        self.unlisted.clear();
        self.version += 1;
        let gone = before
            .into_keys()
            .filter(|name| !self.rules.contains_key(name) && !self.edits.contains_key(name));
        gone.collect()
    }

    /// The alerts of the files. Those that are only on the dashboard come from there.
    pub(crate) fn listed(&self) -> Vec<Listed> {
        let names = self.rules.keys();
        names.filter_map(|name| self.list(name)).collect()
    }

    fn list(&self, name: &str) -> Option<Listed> {
        let edit = self.edits.get(name);
        let found = &self.rules.get(name)?[0];
        if edit.is_some_and(|edit| edit.rule.is_some()) {
            return None;
        }
        Some(Listed {
            name: name.into(),
            source: format!("file={},line={}", found.path, found.rule.line),
            origin: match (edit, found.is_stock) {
                (Some(_), _) => Origin::Page,
                (None, true) => Origin::Stock,
                (None, false) => Origin::User,
            },
        })
    }

    /// The alerts of which the Agent has to hear again.
    pub(crate) fn unlisted(&self) -> Vec<Listed> {
        let names = self.unlisted.iter();
        names.filter_map(|name| self.list(name)).collect()
    }

    pub(crate) fn set_listed(&mut self, name: &str) {
        self.unlisted.remove(name);
    }

    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    pub(crate) fn changes(&self) -> Changes {
        let rules = self.edits.values().filter_map(|edit| edit.rule.as_ref());
        let groups: Vec<_> = rules.flat_map(|file| file.groups.iter().cloned()).collect();
        let is_on = |change: &&Override| !self.off.contains(&change.alert);
        let overrides = self.edits.values().flat_map(|edit| &edit.overrides);
        Changes {
            version: self.version,
            rules: (!groups.is_empty()).then(|| File {
                groups,
                overrides: Vec::new(),
            }),
            overrides: overrides.filter(is_on).cloned().collect(),
            off: self.off.clone(),
        }
    }

    /// The rules with a name, of files or of this change.
    fn rules_of<'a>(&'a self, name: &str, edit: Option<&'a Edit>) -> Vec<&'a Rule> {
        match edit.and_then(|edit| edit.rule.as_ref()) {
            Some(file) => file.groups.iter().flat_map(|group| &group.rules).collect(),
            None => {
                let found = self.rules.get(name).into_iter().flatten();
                found.map(|found| &found.rule).collect()
            }
        }
    }

    fn overrides_with(&self, name: &str, edit: Option<&Edit>) -> Overrides {
        let of_files = self.overrides.iter().filter(|change| change.alert == name);
        Overrides {
            files: of_files.cloned().collect(),
            dashboard: edit.map(|edit| edit.overrides.clone()).unwrap_or_default(),
        }
    }

    /// What all alerts with this name start from. Of several rules, those of the first.
    fn settings<'a>(&'a self, name: &str, edit: Option<&'a Edit>) -> Option<Cow<'a, Settings>> {
        let rule = self.rules_of(name, edit).into_iter().next()?;
        Some(self.overrides_with(name, edit).general(rule).0)
    }

    /// For the form: where the alert comes from, and what the form cannot show.
    fn describe(&self, name: &str) -> String {
        let found = self.rules.get(name).into_iter().flatten();
        let places: Vec<_> = found
            .map(|Found { path, rule, .. }| {
                format!(
                    "`{path}`, line {}, with the query `{}`",
                    rule.line, rule.query.text
                )
            })
            .collect();
        let mut text = format!(
            "This alert is in {}. What you change here is used instead of the values in the file. All other values follow the file.",
            places.join(" and in ")
        );
        if places.len() > 1 {
            text += " A change is for all rules with this name. The defaults are those of the first one.";
        }
        let exceptions = self.overrides.iter();
        let exceptions = exceptions.filter(|change| change.alert == name && !change.is_general());
        let exceptions: Vec<_> = exceptions
            .map(|change| {
                let labels = change.labels.iter();
                let labels = labels.map(|(name, value)| format!("{name}=\"{value}\""));
                format!("`{}`", labels.collect::<Vec<_>>().join(", "))
            })
            .collect();
        if !exceptions.is_empty() {
            text += &format!(
                " The files have exceptions for {}. To change one, add an exception with the same labels.",
                exceptions.join(" and ")
            );
        }
        text
    }

    fn read(&self, name: &str, json: &str) -> Result<Edit, String> {
        let options = self.options.ok_or("the rules are not loaded yet")?;
        let edit = Edit::read(name, json, options)?;
        match edit.rule.is_none() && !self.rules.contains_key(name) {
            true => Err(format!(
                "no file has the alert {name}, so it needs the field expr"
            )),
            false => Ok(edit),
        }
    }

    /// What is wrong with a change that a person makes now. An old one is kept, because its file can fit again.
    fn check(&self, name: &str, edit: &Edit) -> Result<(), String> {
        if edit.rule.is_some()
            && let Some(found) = self.rules.get(name)
        {
            return Err(format!(
                "the alert {name} is in {}, so its query cannot be changed here. Switch it off and add another alert",
                found[0].path
            ));
        }
        let rules = self.rules_of(name, Some(edit));
        let problems = |edit| -> BTreeSet<_> {
            self.overrides_with(name, edit)
                .problems(rules.iter().copied())
                .into_iter()
                .collect()
        };
        let new: Vec<_> = problems(Some(edit))
            .difference(&problems(None))
            .cloned()
            .collect();
        match new.is_empty() {
            true => Ok(()),
            false => Err(new.join("\n")),
        }
    }

    /// To try a change out, or the message that says what is wrong with it.
    pub(crate) fn trial(&self, name: &str, json: &str) -> Result<Trial, String> {
        let edit = self.read(name, json)?;
        self.check(name, &edit)?;
        let engine = |edit: Option<&Edit>| {
            let rules = self.rules_of(name, edit);
            let overrides = self.overrides_with(name, edit);
            let group = Group {
                name: name.into(),
                interval_ms: None,
                query_offset_ms: 0,
                limit: 0,
                rules: rules.into_iter().cloned().collect(),
                recordings: 0,
            };
            let file = File {
                groups: vec![group],
                overrides: overrides.files,
            };
            let files = vec![(name.to_owned(), file)];
            let is_empty = files[0].1.groups[0].rules.is_empty();
            let new = || {
                Engine::new(
                    files,
                    overrides.dashboard,
                    self.every_ms(name, edit),
                    Saved::default(),
                )
            };
            (!is_empty).then(new)
        };
        let rule = self.rules_of(name, Some(&edit)).into_iter().next();
        let rule = rule.ok_or("there is no rule")?;
        Ok(Trial {
            now: engine(self.edits.get(name)),
            changed: engine(Some(&edit)).ok_or("there is no rule")?,
            query: rule.query.clone(),
            every_ms: self.every_ms(name, Some(&edit)),
            unit: rule.unit.clone(),
        })
    }

    /// How often the first rule with the name runs.
    fn every_ms(&self, name: &str, edit: Option<&Edit>) -> i64 {
        match edit.and_then(|edit| edit.rule.as_ref()) {
            Some(file) => every_ms(&file.groups[0], &file.groups[0].rules[0]),
            None => self
                .rules
                .get(name)
                .map_or(DEFAULT_INTERVAL_MS, |found| found[0].every_ms),
        }
    }

    pub(crate) fn is_switched_off(&self, name: &str) -> bool {
        self.off.contains(name)
    }

    fn is_on(&self, name: &str) -> bool {
        let settings = self.settings(name, self.edits.get(name));
        !self.off.contains(name) && settings.is_some_and(|settings| settings.enabled)
    }

    fn done(&mut self, name: &str) -> Answer {
        self.version += 1;
        self.state(name)
    }

    fn state(&self, name: &str) -> Answer {
        match (self.is_on(name), self.off.contains(name)) {
            (true, _) => (
                OK,
                "The change is used from the next run of the alert.".into(),
            ),
            (false, true) => (
                ACCEPTED_BUT_OFF,
                "The change is stored. The alert is disabled.".into(),
            ),
            (false, false) => (
                ACCEPTED_BUT_OFF,
                "The change is stored. The alert is disabled by the field `enabled`.".into(),
            ),
        }
    }

    /// `name` is empty for an alert that does not exist yet.
    pub(crate) fn answer(&mut self, name: &str, command: &Command<'_>) -> Answer {
        let edit = self.edits.get(name);
        let own_rule = edit.filter(|edit| edit.rule.is_some());
        if let Command::Change {
            json,
            is_new,
            is_off,
        } = *command
        {
            if !is_new && edit.is_some() {
                // At a reload the Agent repeats what it stored. A person can have changed it since it was read there.
                return self.state(name);
            }
            let edit = self.read(name, json).and_then(|edit| {
                if is_new {
                    self.check(name, &edit)?;
                }
                Ok(edit)
            });
            return match edit {
                Err(problem) => refused(problem),
                Ok(edit) => {
                    self.edits.insert(name.into(), edit);
                    if is_off {
                        self.off.insert(name.into());
                    }
                    self.unlisted.remove(name);
                    self.done(name)
                }
            };
        }
        if let Command::ToFile(json) = command {
            return match self.read(name, json) {
                Err(problem) => refused(problem),
                Ok(edit) => (OK, edit.yaml()),
            };
        }
        if matches!(command, Command::Schema) && (name.is_empty() || own_rule.is_some()) {
            return (OK, form::rule_schema().to_string());
        }
        let Some(settings) = self.settings(name, edit) else {
            return (UNKNOWN, format!("there is no alert {name}"));
        };
        match command {
            Command::Schema | Command::Get => {
                if let Some(edit) = own_rule {
                    return (OK, Value::Object(edit.form().clone()).to_string());
                }
                let file = self.settings(name, None).expect("it is in a file");
                let file = form::fields(&file);
                if matches!(command, Command::Schema) {
                    let schema = form::schema(&self.describe(name), &file);
                    return (OK, schema.to_string());
                }
                let mut fields = form::fields(&settings);
                fields.insert(
                    "exceptions".into(),
                    edit.map_or_else(|| Value::Array(Vec::new()), Edit::exceptions),
                );
                fields.insert(form::FILE.into(), form::file_text(&file).into());
                (OK, Value::Object(fields).to_string())
            }
            Command::Remove { are_all_off } => {
                self.edits.remove(name);
                self.version += 1;
                let is_in_file = self.rules.contains_key(name);
                if is_in_file {
                    self.unlisted.insert(name.into());
                }
                // the page switches one of a file when it is listed again, and a run can come before that
                if !(is_in_file && *are_all_off) {
                    self.off.remove(name);
                }
                let message = match is_in_file {
                    true => "The alert is as in its file again.",
                    false => "The alert is removed.",
                };
                (OK, message.into())
            }
            Command::Enable | Command::Disable => {
                let is_changed = match command {
                    Command::Enable => self.off.remove(name),
                    _ => self.off.insert(name.into()),
                };
                match is_changed || !self.is_on(name) {
                    true => self.done(name),
                    false => (OK, "The alert is enabled.".into()),
                }
            }
            Command::State => self.state(name),
            Command::Change { .. } | Command::ToFile(_) => unreachable!("they are done above"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netdata_alert_rules::file;

    #[test]
    fn an_alert_of_a_file_stays_off_with_all_others_when_its_change_is_removed() {
        let text = "groups: [{name: g, rules: [{alert: disk, expr: used, warning: {above: 80}}]}]";
        let file = file::parse(text, EngineOptions::default()).expect("a correct file");
        let (group, rule) = (&file.groups[0], file.groups[0].rules[0].clone());
        let found = Found {
            path: "a.yaml".into(),
            every_ms: every_ms(group, &rule),
            is_stock: false,
            rule,
        };
        let mut config = Config::new();
        config.options = Some(EngineOptions::default());
        config.rules.insert("disk".into(), vec![found]);
        let change = Command::Change {
            json: r#"{"for": "5m"}"#,
            is_new: true,
            is_off: false,
        };

        for are_all_off in [true, false] {
            assert_eq!(config.answer("disk", &change).0, OK);
            assert_eq!(config.answer("disk", &Command::Disable).0, ACCEPTED_BUT_OFF);
            let remove = Command::Remove { are_all_off };
            assert_eq!(config.answer("disk", &remove).0, OK);
            // what a run uses until the page has the alert again
            assert_eq!(config.changes().off.contains("disk"), are_all_off);
            assert_eq!(config.answer("disk", &Command::Enable).0, OK);
            assert!(config.changes().off.is_empty());
        }
    }
}
