// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts that are configured: those of the files, and in their place what people changed on the dashboard.

use std::sync::Arc;

use indexmap::IndexMap;

use crate::definition::{self, Definition};
#[cfg(any(test, feature = "fixtures"))]
use crate::rule::Rule;

/// Who wrote a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Author {
    Stock,
    User,
    /// Somebody on the dashboard.
    Dashboard,
}

impl Author {
    fn name(self) -> &'static str {
        match self {
            Self::Stock => "stock",
            Self::User => "user",
            Self::Dashboard => "dyncfg",
        }
    }
}

/// A rule with its identity.
#[derive(Debug, Clone)]
pub struct Identified {
    pub definition: Definition,
    pub hash: [u8; 16],
    pub author: Author,
    /// The line and the file. Empty for a rule of the dashboard.
    pub place: Vec<u8>,
}

impl Identified {
    /// `definition` is as it was written: what it leaves out is no part of its identity.
    pub fn new(definition: Definition, author: Author, place: Vec<u8>) -> Self {
        Self {
            hash: definition.hash(),
            definition,
            author,
            place,
        }
    }
}

#[cfg(any(test, feature = "fixtures"))]
impl From<Rule> for Identified {
    fn from(rule: Rule) -> Self {
        let definition = Definition {
            rule,
            ..Definition::default()
        };
        Self::new(definition, Author::User, Vec::new())
    }
}

/// The rules with one name.
#[derive(Debug)]
pub struct Alert {
    /// At least one.
    rules: Vec<Arc<Identified>>,
    /// People can switch the alert off as a whole. A rule can be off by itself, too.
    pub is_on: bool,
    /// A file has the name, whoever wrote the rules in use.
    pub is_in_files: bool,
}

impl Alert {
    pub fn rules(&self) -> &[Arc<Identified>] {
        &self.rules
    }

    /// The rule that stands for the alert where only one can be shown.
    pub fn first(&self) -> &Identified {
        &self.rules[0]
    }

    pub fn has_rule_that_is_on(&self) -> bool {
        self.rules.iter().any(|rule| rule.definition.rule.enabled)
    }

    /// For the configuration page.
    pub fn json(&self) -> Vec<u8> {
        definition::write_page(self.rules.iter().map(|rule| {
            let origin = definition::Origin {
                hash: rule.hash,
                kind: rule.author.name(),
                source: &rule.place,
            };
            (&rule.definition, origin)
        }))
    }
}

/// What the rules that leave it out get.
#[derive(Debug, Clone, Default)]
pub struct Defaults {
    /// The program that sends the messages.
    pub program: Vec<u8>,
    pub recipient: Vec<u8>,
}

/// The alerts are in the order in which their names came first.
#[derive(Debug, Default)]
pub struct Configuration {
    defaults: Defaults,
    alerts: IndexMap<Vec<u8>, Alert>,
}

impl Configuration {
    pub fn new(defaults: Defaults) -> Self {
        Self {
            defaults,
            alerts: IndexMap::new(),
        }
    }

    pub fn defaults(&self) -> &Defaults {
        &self.defaults
    }

    fn complete(&self, mut rule: Identified) -> Arc<Identified> {
        let definition = &mut rule.definition;
        if definition.exec.is_empty() {
            definition.exec.clone_from(&self.defaults.program);
        }
        if definition.recipient.is_empty() {
            definition.recipient.clone_from(&self.defaults.recipient);
        }
        Arc::new(rule)
    }

    /// Adds a rule of a file to those with its name. Nothing can be made from a rule without one.
    pub fn add(&mut self, rule: Identified) {
        if rule.definition.rule.name.is_empty() {
            return;
        }
        let rule = self.complete(rule);
        let name = rule.definition.rule.name.clone();
        let alert = self.alerts.entry(name).or_insert_with(|| Alert {
            rules: Vec::new(),
            is_on: false,
            is_in_files: true,
        });
        alert.is_on |= rule.definition.rule.enabled;
        alert.rules.push(rule);
    }

    /// Puts the rules of the dashboard, at least one, in place of all with this name. `is_off`: people have switched the alert off,
    /// and it stays off even when its rules are on.
    pub fn replace(&mut self, name: &[u8], rules: Vec<Identified>, is_off: bool) {
        let rules: Vec<_> = rules.into_iter().map(|rule| self.complete(rule)).collect();
        let mut alert = Alert {
            rules,
            is_on: false,
            is_in_files: self.get(name).is_some_and(|alert| alert.is_in_files),
        };
        alert.is_on = alert.has_rule_that_is_on() && !is_off;
        self.alerts.insert(name.to_vec(), alert);
    }

    /// If the name is added again, it is the last.
    pub fn remove(&mut self, name: &[u8]) {
        self.alerts.shift_remove(name);
    }

    pub fn get(&self, name: &[u8]) -> Option<&Alert> {
        self.alerts.get(name)
    }

    pub fn get_mut(&mut self, name: &[u8]) -> Option<&mut Alert> {
        self.alerts.get_mut(name)
    }

    pub fn alerts(&self) -> impl Iterator<Item = (&[u8], &Alert)> {
        self.alerts.iter().map(|(name, alert)| (&name[..], alert))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(is_on: bool) -> Identified {
        Identified::from(Rule {
            enabled: is_on,
            ..Rule::default()
        })
    }

    #[test]
    fn new_rules_do_not_switch_an_alert_on() {
        let mut configuration = Configuration::default();
        let mut replace = |rules: &[bool], is_off| {
            let rules = rules.iter().copied().map(rule).collect();
            configuration.replace(b"one", rules, is_off);
            let alert = configuration.get(b"one").expect("it has rules");
            (alert.is_on, alert.has_rule_that_is_on())
        };
        assert_eq!(replace(&[false, true], false), (true, true));
        assert_eq!(replace(&[false], false), (false, false));
        assert_eq!(replace(&[true], true), (false, true));
        assert_eq!(replace(&[false], true), (false, false));
        assert_eq!(replace(&[true], false), (true, true));
    }
}
