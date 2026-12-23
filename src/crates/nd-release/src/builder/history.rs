// SPDX-License-Identifier: GPL-3.0-or-later

//! Compares a release with the one before it.
//!
//! What a release says about earlier components cannot be corrected later: systems skip releases, and one that lost a
//! component or its files has no record of it. The rules are in `packaging/oci/README.md`, "When components change".
//!
//! Which files moved is not in a release. The definition that the release before was made with tells, and its document
//! has the digest of that definition and the commit to take it from.

use super::definition::Definition;
use super::{BuildError, Result, parse_document};
use crate::digest::Digest;
use crate::document::{Component, Document, Platform};
use crate::release::complete;
use std::collections::{BTreeMap, BTreeSet};

/// The annotation that has the commit that a release was built from.
pub const COMMIT: &str = "commit";

/// The annotation that has the digest of the definition that a release was made with.
pub const DEFINITION: &str = "components";

/// The annotation of a release that was combined without checking that all platforms are there.
pub const PARTIAL: &str = "partial";

/// The release before.
pub struct Previous {
    pub document: Document,
    definition: Definition,
}

impl Previous {
    pub fn new(document: &[u8], definition: &[u8]) -> Result<Self> {
        let document = parse_document(document)?;
        if document.annotations.get(DEFINITION) != Some(&Digest::of(definition).to_string()) {
            let commit = document.annotations.get(COMMIT);
            return Err(BuildError::Refused(format!(
                "{} was made with another definition of the components, take the one of commit {}",
                document.version,
                commit.map_or("?", String::as_str)
            )));
        }
        Ok(Previous {
            document,
            definition: Definition::parse(definition)?,
        })
    }

    /// Finds the components, names and platforms that a system with the release before would lose without a word.
    pub fn check(&self, document: &Document, definition: &Definition) -> Vec<String> {
        let (before, now) = (&self.document, document);
        let mut problems = Vec::new();
        let mut names = BTreeSet::new();
        for (name, component) in &before.components {
            let Some(same) = now.components.get(name) else {
                names.extend(component.replaces.iter().chain([name]));
                continue;
            };
            for lost in component.replaces.difference(&same.replaces) {
                problems.push(format!(
                    "{name}: 'replaces' had {lost}, and this list only grows"
                ));
            }
        }
        for name in names.difference(&known(now)) {
            problems.push(format!(
                "{name}: it is gone, so the component that has its files now must replace it, or 'retired' must tell why"
            ));
        }
        // Systems that skip the release that raised one of these would never hear of it.
        for (what, had, has) in [
            (
                "oldest_rollback",
                before.oldest_rollback,
                now.oldest_rollback,
            ),
            (
                "minimum_manager",
                before.minimum_manager,
                now.minimum_manager,
            ),
        ] {
            if has < had {
                problems.push(format!("{what} was {had} before, and never goes back"));
            }
        }
        for name in before.retired.keys() {
            if !now.retired.contains_key(name) && !now.components.contains_key(name) {
                problems.push(format!("{name}: 'retired' had it, and only grows"));
            }
        }
        let (had, have) = (always(before), always(now));
        for (name, component) in now.components.iter().filter(|(n, _)| !have.contains(n)) {
            let earlier = before.components.get(name);
            let is_new = |old: &&String| earlier.is_none_or(|c| !c.replaces.contains(*old));
            let from = component.replaces.iter().filter(is_new).chain([name]);
            for old in from.filter(|old| had.contains(old)) {
                problems.push(format!(
                    "{name}: every system had {old} without choosing it, so it must be 'required', or systems lose it"
                ));
            }
        }
        let used = known(before);
        for (name, component) in &now.components {
            let earlier = before.components.get(name);
            if earlier.is_none() && used.contains(name) {
                problems.push(format!(
                    "{name}: an earlier release had it, and a name cannot be used again"
                ));
            }
            let is_new = |old: &&String| earlier.is_none_or(|c| !c.replaces.contains(*old));
            let replaced: BTreeMap<&String, &Component> = component
                .replaces
                .iter()
                .filter(is_new)
                .filter_map(|old| before.components.get_key_value(old))
                .collect();
            for (old, part) in &replaced {
                // It is only in the list because another one had it, and may have got more names since.
                if replaced.values().any(|c| c.replaces.contains(*old)) {
                    continue;
                }
                for missing in part.replaces.difference(&component.replaces) {
                    if missing != name {
                        problems.push(format!(
                            "{name}: it replaces {old}, so it must also replace {missing}"
                        ));
                    }
                }
            }
        }
        let platforms: BTreeSet<&Platform> = before
            .components
            .values()
            .flat_map(|c| c.platforms.keys())
            .collect();
        for platform in platforms {
            if !definition.platforms.contains_key(platform) && !definition.ended.contains(platform)
            {
                problems.push(format!(
                    "{platform}: the release before has it. If it ends, 'ended' must have it"
                ));
            }
        }
        problems
    }

    /// Finds the files that went to a component whose lists do not tell so: systems with only the old one would lose them.
    ///
    /// The second list has files that were not listed by name before, but lie in a directory of the old component. Only
    /// somebody who knows whether they are new can tell whether they moved.
    pub fn moved(
        &self,
        document: &Document,
        definition: &Definition,
        platform: &Platform,
        files: &[String],
    ) -> (Vec<String>, Vec<String>) {
        let mut found: [BTreeMap<(&str, &str), String>; 2] = Default::default();
        for file in files {
            let Some((entry, old)) = self.definition.owner(file) else {
                continue;
            };
            let Some((by, new)) = definition.owner(file) else {
                continue;
            };
            if old == new
                || self.definition.is_absent(platform, entry)
                || definition.along(old).contains(new)
            {
                continue;
            }
            let Some(reason) = self.is_silent(&document.components, old, new) else {
                continue;
            };
            // An entry longer than the one before takes something out of a directory. Any other had this file.
            let is_uncertain = by.len() > entry.len();
            found[usize::from(is_uncertain)]
                .entry((old, new))
                .or_insert_with(|| format!("{file}: it moved from {old} to {new}, {reason}"));
        }
        let [certain, uncertain] = found.map(|f| f.into_values().collect());
        (certain, uncertain)
    }

    /// Why systems would not notice that files moved, if so.
    fn is_silent(
        &self,
        components: &BTreeMap<String, Component>,
        old: &str,
        new: &str,
    ) -> Option<&'static str> {
        // Going by the lists is for what somebody chose. `new` is not always there, or this would not be asked.
        if always(&self.document).iter().any(|name| *name == old) {
            return Some("which must be 'required', because every system had it");
        }
        let replaces = &components.get(new)?.replaces;
        if !replaces.contains(old) {
            return Some("which must replace it");
        }
        let before = self.document.components.get(new);
        (components.contains_key(old) && before.is_some_and(|c| c.replaces == *replaces)).then_some(
            "as files did before, so systems would not notice: give them to a component with a new name",
        )
    }
}

/// The components that systems have without choosing them, so that nothing records that they had them.
fn always(document: &Document) -> BTreeSet<&String> {
    let found = complete(document, &BTreeSet::new());
    found
        .expect("a document that was parsed has all it requires")
        .into_keys()
        .collect()
}

/// All names that a release explains.
fn known(document: &Document) -> BTreeSet<&String> {
    let components = document.components.iter();
    components
        .flat_map(|(name, c)| c.replaces.iter().chain([name]))
        .chain(document.retired.keys())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::tests::document;
    use serde_json::{Value, json};

    /// `web` and `other` have files that were in `go`, which was `golang` before, and `perl` ended.
    fn before() -> Value {
        json!({
            "minimum_manager": "v2.14.0",
            "oldest_rollback": "v2.14.0",
            "platforms": {
                "linux/amd64": { "absent": [] },
                "linux/arm/v6": { "absent": ["bin/only-amd64"] },
            },
            "components": {
                "agent": {
                    "description": "Agent",
                    "install": "required",
                    "files": ["bin/agent"],
                },
                "go": {
                    "description": "Go",
                    "install": "default",
                    "replaces": ["golang"],
                    "files": ["bin/go", "bin/snmp", "conf/go/"],
                },
                "other": { "description": "Other", "install": "default",
                    "replaces": ["go"], "files": ["bin/other", "bin/only-amd64"] },
                "web": {
                    "description": "Web",
                    "install": "default",
                    "replaces": ["go", "golang"],
                    "files": ["web/"],
                },
            },
            "retired": { "perl": "Use 'go'." },
        })
    }

    fn make(version: &str, definition: &Value) -> (Document, Vec<u8>) {
        let data = serde_json::to_vec(definition).unwrap();
        let parsed = Definition::parse(&data).unwrap();
        let mut document = document(version);
        let artifact = document.components["agent"]
            .platforms
            .values()
            .next()
            .unwrap()
            .clone();
        document.components.clear();
        for (name, part) in &parsed.components {
            let on = |p: &&Platform| parsed.built(p).contains(name.as_str());
            let platforms = parsed.platforms.keys().filter(on);
            let component = Component {
                description: part.description.clone(),
                install: part.install.clone(),
                requires: part.requires.clone(),
                replaces: part.replaces.clone(),
                platforms: platforms.map(|p| (p.clone(), artifact.clone())).collect(),
            };
            document.components.insert(name.clone(), component);
        }
        document.retired = parsed.retired;
        document.minimum_manager = parsed.minimum_manager;
        document.oldest_rollback = parsed.oldest_rollback;
        document.annotations = [
            (COMMIT.into(), "abc".into()),
            (DEFINITION.into(), Digest::of(&data).to_string()),
        ]
        .into();
        (document, data)
    }

    const FILES: [&str; 8] = [
        "bin/agent",
        "bin/go",
        "bin/snmp",
        "bin/other",
        "bin/only-amd64",
        "conf/go/go.conf",
        "conf/go/snmp/x.conf",
        "web/index.html",
    ];

    /// What is wrong, and what may be, after a change of the definition.
    fn changed(platform: &str, change: impl FnOnce(&mut Value)) -> (Vec<String>, Vec<String>) {
        let mut definition = before();
        let (document, data) = make("v2.14.0", &definition);
        let previous = Previous::new(&serde_json::to_vec(&document).unwrap(), &data).unwrap();
        change(&mut definition);
        let (document, data) = make("v2.15.0", &definition);
        let definition = Definition::parse(&data).unwrap();
        let mut problems = previous.check(&document, &definition);
        let platform = platform.to_owned().try_into().unwrap();
        let (moved, unclear) =
            previous.moved(&document, &definition, &platform, &FILES.map(String::from));
        problems.extend(moved);
        (problems, unclear)
    }

    /// Checks what is said about a change, in this order.
    #[track_caller]
    fn check(expected: &[&str], change: impl FnOnce(&mut Value)) {
        let (problems, unclear) = changed("linux/amd64", change);
        let is_same = problems.len() == expected.len()
            && problems.iter().zip(expected).all(|(p, e)| p.starts_with(e));
        assert!(is_same && unclear.is_empty(), "{problems:?} {unclear:?}");
    }

    fn part(replaces: &[&str], files: &[&str]) -> Value {
        json!({ "description": "D", "install": "default", "replaces": replaces, "files": files })
    }

    #[test]
    fn components_and_names_do_not_get_lost() {
        check(&[], |_| {});
        let remove = |d: &mut Value, name: &str| {
            let components = d["components"].as_object_mut().unwrap();
            components.remove(name).unwrap();
            if name == "other" {
                d["platforms"]["linux/arm/v6"]["absent"] = json!([]);
            }
        };
        check(&["other: it is gone"], |d| remove(d, "other"));
        check(&[], |d| {
            remove(d, "other");
            d["retired"]["other"] = json!("Nobody had it.");
        });
        check(
            &["web: 'replaces' had golang, and this list only grows"],
            |d| {
                d["components"]["web"]["replaces"] = json!(["go"]);
            },
        );
        check(&["perl: 'retired' had it"], |d| d["retired"] = json!({}));

        let all = ["bin/go", "bin/snmp", "conf/go/"];
        check(&[], |d| {
            remove(d, "go");
            d["components"]["go2"] = part(&["go", "golang"], &all);
        });
        check(
            &["go2: it replaces go, so it must also replace golang"],
            |d| {
                remove(d, "go");
                d["components"]["go2"] = part(&["go"], &all);
            },
        );
        // `go` had no other name when `other` got files of it, so the one that follows `other` need not know that.
        check(&[], |d| {
            remove(d, "other");
            d["components"]["other2"] = part(&["go", "other"], &["bin/other", "bin/only-amd64"]);
        });
        // The name `go` is explained by another component, but that one does not have its files.
        check(
            &["bin/go: it moved from go to go2, which must replace it"],
            |d| {
                remove(d, "go");
                d["components"]["go2"] = part(&[], &all);
            },
        );
        // Of a component that goes with its list, every name counts.
        check(&["golang: it is gone"], |d| {
            remove(d, "go");
            remove(d, "web");
            d["retired"]["web"] = json!("It is gone.");
        });
    }

    #[test]
    fn versions_do_not_go_back() {
        check(&["oldest_rollback was v2.14.0"], |d| {
            d["oldest_rollback"] = json!("v2.13.9");
        });
        check(&["minimum_manager was v2.14.0"], |d| {
            d["minimum_manager"] = json!("v2.13.9");
        });
        check(&[], |d| {
            d["oldest_rollback"] = json!("v2.15.0");
            d["minimum_manager"] = json!("v2.15.0");
        });
    }

    #[test]
    fn names_are_not_used_again() {
        for name in ["perl", "golang"] {
            check(&[&format!("{name}: an earlier release had it")], |d| {
                d["components"][name] = part(&[], &["bin/new"]);
                d["retired"] = json!({ "perl": "Use 'go'." });
                if name == "perl" {
                    d["retired"] = json!({});
                }
            });
        }
        check(&[], |d| d["components"]["new"] = part(&[], &["bin/new"]));
    }

    /// `go` keeps the other two.
    fn give_snmp(definition: &mut Value) {
        definition["components"]["go"]["files"] = json!(["bin/go", "conf/go/"]);
    }

    #[test]
    fn files_do_not_move_in_silence() {
        check(&[], |d| {
            give_snmp(d);
            d["components"]["snmp"] = part(&["go", "golang"], &["bin/snmp"]);
        });
        check(
            &["bin/snmp: it moved from go to snmp, which must replace it"],
            |d| {
                give_snmp(d);
                d["components"]["snmp"] = part(&[], &["bin/snmp"]);
            },
        );
        // Everybody who has `go` gets these anyway.
        check(&[], |d| {
            give_snmp(d);
            d["components"]["agent"]["files"] = json!(["bin/agent", "bin/snmp"]);
        });
        check(&[], |d| {
            give_snmp(d);
            d["components"]["go"]["requires"] = json!(["other"]);
            d["components"]["other"]["files"] = json!(["bin/other", "bin/only-amd64", "bin/snmp"]);
        });
        // By an entry that is shorter than the one before.
        check(
            &["bin/other: it moved from other to rest, which must"],
            |d| {
                d["components"]["other"]["files"] = json!(["bin/only-amd64"]);
                d["components"]["rest"] = part(&[], &["bin/"]);
            },
        );
    }

    /// An update carries over what was chosen, and nobody chose these.
    #[test]
    fn what_every_system_has_stays_required() {
        let lost =
            |name: &str, old: &str| format!("{name}: every system had {old} without choosing");
        let optional = |d: &mut Value| d["components"]["agent"]["install"] = json!("default");
        check(&[&lost("agent", "agent")], |d| {
            optional(d);
            d["components"]["new"] = part(&[], &["bin/new"]);
            d["components"]["new"]["install"] = json!("required");
        });
        let split = |d: &mut Value, install: &str| {
            d["components"]["agent"]["files"] = json!(["bin/rest"]);
            d["components"]["tool"] = part(&["agent"], &["bin/agent"]);
            d["components"]["tool"]["install"] = json!(install);
        };
        check(
            &[
                &lost("tool", "agent"),
                "bin/agent: it moved from agent to tool, which must be 'required'",
            ],
            |d| split(d, "default"),
        );
        check(&[], |d| split(d, "required"));
        // What a required one needs is always there too.
        check(&[], |d| {
            split(d, "default");
            d["components"]["agent"]["requires"] = json!(["tool"]);
        });
        // To one that others have already, with a list that grows.
        check(
            &[
                &lost("web", "agent"),
                "bin/agent: it moved from agent to web, which must be 'required'",
            ],
            |d| {
                d["components"]["agent"]["files"] = json!(["bin/rest"]);
                d["components"]["web"]["files"] = json!(["web/", "bin/agent"]);
                d["components"]["web"]["replaces"] = json!(["agent", "go", "golang"]);
            },
        );
    }

    #[test]
    fn files_move_only_once_between_two_components() {
        let to_web = |d: &mut Value| {
            give_snmp(d);
            d["components"]["web"]["files"] = json!(["web/", "bin/snmp"]);
        };
        check(
            &["bin/snmp: it moved from go to web, as files did before"],
            to_web,
        );
        // The list grows for another reason, so systems look at all of it.
        check(&[], |d| {
            to_web(d);
            d["components"]["web"]["replaces"] = json!(["go", "golang", "other"]);
        });
        // Everything follows, and nobody can have declined that.
        check(&[], |d| {
            d["components"].as_object_mut().unwrap().remove("go");
            d["components"]["web"]["files"] = json!(["web/", "bin/snmp", "bin/go", "conf/go/"]);
        });
    }

    #[test]
    fn what_may_be_a_new_file_is_told_apart() {
        let split = |d: &mut Value| {
            d["components"]["snmp"] = part(&[], &["conf/go/snmp/"]);
        };
        let (problems, unclear) = changed("linux/amd64", split);
        assert_eq!(problems, [""; 0]);
        assert_eq!(
            unclear,
            ["conf/go/snmp/x.conf: it moved from go to snmp, which must replace it"]
        );
        // This platform did not have the file, so it does not lose it.
        let give = |d: &mut Value| {
            d["platforms"]["linux/arm/v6"]["absent"] = json!([]);
            d["components"]["other"]["files"] = json!(["bin/other"]);
            d["components"]["new"] = part(&[], &["bin/only-amd64"]);
        };
        check(&["bin/only-amd64: it moved from other to new"], give);
        assert_eq!(changed("linux/arm/v6", give), (vec![], vec![]));
    }

    #[test]
    fn platforms_end_on_purpose() {
        let end = |d: &mut Value| {
            let platforms = d["platforms"].as_object_mut().unwrap();
            platforms.remove("linux/arm/v6").unwrap();
        };
        check(&["linux/arm/v6: the release before has it"], end);
        check(&[], |d| {
            end(d);
            d["ended"] = json!(["linux/arm/v6"]);
        });
    }

    #[test]
    fn the_definition_belongs_to_the_document() {
        let (document, data) = make("v2.14.0", &before());
        let text = serde_json::to_vec(&document).unwrap();
        Previous::new(&text, &data).unwrap();
        let other = [&data[..], b"\n"].concat();
        let error = Previous::new(&text, &other).err().unwrap().to_string();
        assert!(error.contains("take the one of commit abc"), "{error}");
    }
}
