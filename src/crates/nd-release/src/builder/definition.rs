// SPDX-License-Identifier: GPL-3.0-or-later

//! What a release of Netdata consists of: `packaging/oci/components.json`.
//!
//! Every file of a tree belongs to exactly one component. What is new or missing is an error, so that nobody can add a
//! plugin that no release delivers, or lose one without notice.

use super::tree::Entry;
use super::{BuildError, Result};
use crate::document::{Install, Platform, is_name, unique};
use crate::unpack::split;
use crate::version::Version;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub minimum_manager: Version,
    pub oldest_rollback: Version,
    #[serde(deserialize_with = "unique")]
    pub platforms: BTreeMap<Platform, Support>,
    /// Platforms of earlier releases that ended on purpose.
    #[serde(default)]
    pub ended: BTreeSet<Platform>,
    #[serde(deserialize_with = "unique")]
    pub components: BTreeMap<String, Part>,
    /// See [`Document::retired`](crate::Document::retired).
    #[serde(default, deserialize_with = "unique")]
    pub retired: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Support {
    /// Entries of components that are not built for this platform.
    pub absent: BTreeSet<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub description: String,
    pub install: Install,
    #[serde(default)]
    pub requires: BTreeSet<String>,
    #[serde(default)]
    pub replaces: BTreeSet<String>,
    /// Files, and directories with all they hold, which end with a slash. The longest entry for a file wins.
    pub files: BTreeSet<String>,
}

impl Definition {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let definition: Self = serde_json::from_slice(data)
            .map_err(|e| BuildError::Refused(format!("the definition of the components: {e}")))?;
        let problems = definition.problems();
        if problems.is_empty() {
            Ok(definition)
        } else {
            Err(BuildError::Problems {
                what: "the definition of the components is not valid".into(),
                problems,
            })
        }
    }

    fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let mut owners = BTreeMap::new();
        for (name, part) in &self.components {
            if !is_name(name) {
                problems.push(format!("{name:?} is not a component name"));
            }
            if part.files.is_empty() {
                problems.push(format!("{name} has no files"));
            }
            for entry in &part.files {
                if split(entry.as_bytes(), true).is_none() {
                    problems.push(format!("{name}: {entry:?} is not a plain relative path"));
                }
                if let Some(other) = owners.insert(entry, name) {
                    problems.push(format!("{entry} is in both {other} and {name}"));
                }
            }
            for other in &part.requires {
                if !self.components.contains_key(other) {
                    problems.push(format!("{name} requires {other}, which is not defined"));
                }
            }
        }
        for platform in &self.ended {
            if self.platforms.contains_key(platform) {
                problems.push(format!("{platform} is in both platforms and ended"));
            }
        }
        for (platform, support) in &self.platforms {
            for entry in &support.absent {
                if !owners.contains_key(entry) {
                    problems.push(format!(
                        "{platform}: {entry} is absent, but no component has it"
                    ));
                }
            }
            let built = self.built(platform);
            for name in &built {
                for other in &self.components[*name].requires {
                    if self.components.contains_key(other) && !built.contains(other.as_str()) {
                        problems.push(format!(
                            "{name} requires {other}, which is not built for {platform}"
                        ));
                    }
                }
            }
        }
        problems
    }

    pub fn is_absent(&self, platform: &Platform, entry: &str) -> bool {
        self.platforms
            .get(platform)
            .is_some_and(|p| p.absent.contains(entry))
    }

    /// The components that have files on a platform.
    pub fn built(&self, platform: &Platform) -> BTreeSet<&str> {
        self.components
            .iter()
            .filter(|(_, part)| part.files.iter().any(|f| !self.is_absent(platform, f)))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// The components that every system with this one has: it, those that it needs, and those that are always there.
    pub fn along<'a>(&'a self, name: &'a str) -> BTreeSet<&'a str> {
        let components = self.components.iter();
        let required = components.filter(|(_, part)| part.install == Install::Required);
        let mut pending: Vec<&str> = required.map(|(name, _)| name.as_str()).collect();
        pending.push(name);
        let mut found = BTreeSet::new();
        while let Some(name) = pending.pop() {
            if let Some(part) = self.components.get(name).filter(|_| found.insert(name)) {
                pending.extend(part.requires.iter().map(String::as_str));
            }
        }
        found
    }

    /// The entry that a file belongs to, and its component.
    pub fn owner(&self, path: &str) -> Option<(&str, &str)> {
        let entries = self
            .components
            .iter()
            .flat_map(|(name, part)| part.files.iter().map(move |f| (f.as_str(), name.as_str())));
        entries
            .filter(|(entry, _)| *entry == path || entry.ends_with('/') && path.starts_with(entry))
            .max_by_key(|(entry, _)| entry.len())
    }

    /// Gives every entry of a tree to its component, with the directories that lead to it.
    pub fn assign(
        &self,
        platform: &Platform,
        entries: &[Entry],
        problems: &mut Vec<String>,
    ) -> BTreeMap<&str, Vec<PathBuf>> {
        let mut found: BTreeMap<&str, BTreeSet<PathBuf>> = BTreeMap::new();
        let mut used = BTreeSet::new();
        let mut directories = Vec::new();
        for entry in entries {
            let path = &entry.path;
            let owner = if entry.is_dir {
                self.owner(&format!("{path}/"))
            } else {
                self.owner(path)
            };
            let Some((by, component)) = owner else {
                if entry.is_dir {
                    directories.push(path);
                } else {
                    problems.push(format!("{path}: it belongs to no component"));
                }
                continue;
            };
            if !entry.is_dir {
                used.insert(by);
            }
            // With its parents, whose first is the root itself.
            let own = Path::new(path).ancestors().map(Path::to_owned);
            found.entry(component).or_default().extend(own);
        }
        for path in directories {
            if !found.values().any(|names| names.contains(Path::new(path))) {
                problems.push(format!(
                    "{path}: this empty directory belongs to no component"
                ));
            }
        }
        for (name, part) in &self.components {
            for entry in &part.files {
                match (
                    used.contains(entry.as_str()),
                    self.is_absent(platform, entry),
                ) {
                    (false, false) => problems.push(format!(
                        "{entry}: it is missing, and {name} is not complete without it"
                    )),
                    (true, true) => problems.push(format!(
                        "{entry}: it is there, but the definition says that {platform} has none"
                    )),
                    _ => {}
                }
            }
        }
        let list = |names: BTreeSet<PathBuf>| {
            let named = names.into_iter().filter(|n| !n.as_os_str().is_empty());
            named.collect()
        };
        found.into_iter().map(|(name, l)| (name, list(l))).collect()
    }

    /// Finds links that lead nowhere on a system without the component that has their target.
    pub fn check_links(
        &self,
        parts: &BTreeMap<&str, Vec<PathBuf>>,
        entries: &[Entry],
        problems: &mut Vec<String>,
    ) {
        for entry in entries {
            let (Some(target), Some((_, name))) = (&entry.link, self.owner(&entry.path)) else {
                continue;
            };
            let along = self.along(name);
            let holds = |part: &&str| parts.get(part).is_some_and(|names| names.contains(target));
            if !target.as_os_str().is_empty() && !along.iter().any(holds) {
                problems.push(format!(
                    "{}: it links to {}, which is in a component that {name} does not require",
                    entry.path,
                    target.display()
                ));
            }
        }
    }

    /// Whether a program that the policy names is a file of a component, or known to be absent.
    pub fn check_program(
        &self,
        platform: &Platform,
        path: &str,
        entries: &[Entry],
    ) -> std::result::Result<(), String> {
        let exact = self.components.values().any(|p| p.files.contains(path));
        if !exact || path.ends_with('/') {
            return Err("no component lists this file by its name".into());
        }
        match entries.iter().find(|e| e.path == path) {
            Some(entry) if !entry.is_program => Err("it cannot be executed".into()),
            None if !self.is_absent(platform, path) => Err("it is missing".into()),
            _ => Ok(()),
        }
    }

    /// Whether a program that only installations from source have is in no component and not in the tree.
    pub fn check_program_from_source(
        &self,
        path: &str,
        entries: &[Entry],
    ) -> std::result::Result<(), String> {
        if let Some((_, component)) = self.owner(path) {
            return Err(format!("the component {component} lists it"));
        }
        match entries.iter().any(|e| e.path == path) {
            true => Err("it is there".into()),
            false => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn definition() -> Value {
        json!({
            "minimum_manager": "v2.14.0",
            "oldest_rollback": "v2.14.0",
            "platforms": {
                "linux/amd64": { "absent": [] },
                "linux/arm/v6": { "absent": ["lib/extra/", "lib/plugins/extra"] },
            },
            "components": {
                "agent": {
                    "description": "Agent",
                    "install": "required",
                    "files": ["bin/agent", "lib/web/api.json"],
                },
                "extra": {
                    "description": "Extra",
                    "install": "default",
                    "requires": ["web"],
                    "files": ["lib/extra/", "lib/plugins/extra"],
                },
                "web": {
                    "description": "Web",
                    "install": "manual",
                    "files": ["lib/web/"],
                },
            },
        })
    }

    fn parse(value: &Value) -> Result<Definition> {
        Definition::parse(&serde_json::to_vec(value).unwrap())
    }

    /// The names of a tree, where programs end with a star and directories with a slash.
    fn entries(names: &[&str]) -> Vec<Entry> {
        names
            .iter()
            .map(|name| Entry {
                path: name.trim_end_matches(['/', '*']).to_owned(),
                is_dir: name.ends_with('/'),
                is_program: name.ends_with('*'),
                link: None,
            })
            .collect()
    }

    const TREE: [&str; 13] = [
        "bin/",
        "bin/agent*",
        "lib/",
        "lib/extra/",
        "lib/extra/empty/",
        "lib/extra/x",
        "lib/plugins/",
        "lib/plugins/extra*",
        "lib/web/",
        "lib/web/api.json",
        "lib/web/index.html",
        "lib/web/v3/",
        "lib/web/v3/app.js",
    ];

    type Assigned = BTreeMap<String, Vec<String>>;

    fn assign(platform: &str, names: &[&str]) -> (Assigned, Vec<String>) {
        let definition = parse(&definition()).unwrap();
        let platform = platform.to_owned().try_into().unwrap();
        let mut problems = Vec::new();
        let assigned = definition.assign(&platform, &entries(names), &mut problems);
        let text = |names: Vec<PathBuf>| names.iter().map(|n| n.display().to_string()).collect();
        let assigned = assigned.into_iter().map(|(n, l)| (n.to_owned(), text(l)));
        (assigned.collect(), problems)
    }

    #[test]
    fn every_file_has_one_component() {
        let (assigned, problems) = assign("linux/amd64", &TREE);
        assert_eq!(problems, [""; 0]);
        assert_eq!(
            assigned["agent"],
            ["bin", "bin/agent", "lib", "lib/web", "lib/web/api.json"]
        );
        assert_eq!(
            assigned["extra"],
            [
                "lib",
                "lib/extra",
                "lib/extra/empty",
                "lib/extra/x",
                "lib/plugins",
                "lib/plugins/extra"
            ]
        );
        assert_eq!(
            assigned["web"],
            [
                "lib",
                "lib/web",
                "lib/web/index.html",
                "lib/web/v3",
                "lib/web/v3/app.js"
            ]
        );
    }

    #[test]
    fn what_is_new_or_missing_is_reported() {
        let mut more = TREE.to_vec();
        more.extend(["lib/plugins/new*", "share/", "share/empty/"]);
        assert_eq!(
            assign("linux/amd64", &more).1,
            [
                "lib/plugins/new: it belongs to no component",
                "share: this empty directory belongs to no component",
                "share/empty: this empty directory belongs to no component",
            ]
        );
        let without = |names: &[&str]| -> Vec<&str> {
            let kept = TREE.iter().filter(|n| !names.contains(n));
            kept.copied().collect()
        };
        for (names, entry) in [
            (&["bin/agent*"][..], "bin/agent"),
            // A directory without files is as good as none.
            (&["lib/extra/x"], "lib/extra/"),
        ] {
            let problems = assign("linux/amd64", &without(names)).1;
            assert!(
                problems
                    .iter()
                    .any(|p| p.starts_with(&format!("{entry}: it is missing"))),
                "{problems:?}"
            );
        }
    }

    #[test]
    fn a_platform_lacks_exactly_what_is_absent() {
        let tree: Vec<&str> = TREE
            .into_iter()
            .filter(|n| !n.contains("extra") && *n != "lib/plugins/")
            .collect();
        let (assigned, problems) = assign("linux/arm/v6", &tree);
        assert_eq!(problems, [""; 0]);
        assert!(assigned.keys().eq(["agent", "web"]));
        let built = |platform: &str| {
            let definition = parse(&definition()).unwrap();
            let built = definition.built(&platform.to_owned().try_into().unwrap());
            built.into_iter().map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(built("linux/arm/v6"), ["agent", "web"]);
        assert_eq!(built("linux/amd64"), ["agent", "extra", "web"]);
        let problems = assign("linux/arm/v6", &TREE).1;
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].starts_with("lib/extra/: it is there"));
    }

    #[test]
    fn links_lead_to_what_is_there() {
        let definition = parse(&definition()).unwrap();
        let platform = "linux/amd64".to_owned().try_into().unwrap();
        let check = |from: &str, to: &str| {
            let mut entries = entries(&TREE);
            let link = entries.iter_mut().find(|e| e.path == from).unwrap();
            link.link = Some(to.into());
            let mut problems = Vec::new();
            let parts = definition.assign(&platform, &entries, &mut problems);
            definition.check_links(&parts, &entries, &mut problems);
            problems
        };
        // Its own, what it requires, what is always there, and directories of these.
        for to in ["lib/extra/x", "lib/web/v3", "bin/agent", "bin", ""] {
            assert_eq!(check("lib/extra/x", to), [""; 0], "{to}");
        }
        assert_eq!(
            check("lib/web/index.html", "lib/extra/x"),
            [
                "lib/web/index.html: it links to lib/extra/x, which is in a component that web does not require"
            ]
        );
        assert_eq!(check("bin/agent", "lib/web/v3").len(), 1);
    }

    #[test]
    fn programs_of_the_policy_are_known() {
        let definition = parse(&definition()).unwrap();
        let check = |platform: &str, path: &str, names: &[&str]| {
            let platform = platform.to_owned().try_into().unwrap();
            definition
                .check_program(&platform, path, &entries(names))
                .err()
        };
        assert_eq!(check("linux/amd64", "lib/plugins/extra", &TREE), None);
        assert_eq!(
            check("linux/arm/v6", "lib/plugins/extra", &["bin/agent*"]),
            None
        );
        for (platform, path, names, reason) in [
            (
                "linux/amd64",
                "lib/plugins/extra",
                &["bin/agent*"][..],
                "missing",
            ),
            ("linux/amd64", "bin/agent", &["bin/agent"], "executed"),
            // It is there, but a reader of the definition would not find it.
            ("linux/amd64", "lib/web/index.html", &TREE, "by its name"),
            ("linux/amd64", "lib/web/", &TREE, "by its name"),
            ("linux/amd64", "bin/other", &TREE, "by its name"),
        ] {
            let found = check(platform, path, names).unwrap();
            assert!(found.contains(reason), "{path}: {found}");
        }
    }

    #[test]
    fn mistakes_in_the_definition_are_found() {
        type Change = fn(&mut Value);
        let changes: [(&str, Change); 10] = [
            ("not a component name", |d| {
                d["components"]["../x"] = d["components"]["web"].clone();
                d["components"]["../x"]["files"] = json!(["x"]);
            }),
            ("has no files", |d| {
                d["components"]["web"]["files"] = json!([])
            }),
            ("not a plain", |d| {
                d["components"]["agent"]["files"][0] = json!("/bin/agent");
            }),
            ("not a plain", |d| {
                d["components"]["agent"]["files"][0] = json!("bin/../agent");
            }),
            ("in both agent and web", |d| {
                d["components"]["web"]["files"] = json!(["lib/web/", "bin/agent"]);
            }),
            ("which is not defined", |d| {
                d["components"]["web"]["requires"] = json!(["x"]);
            }),
            ("no component has it", |d| {
                d["platforms"]["linux/amd64"]["absent"] = json!(["bin/x"]);
            }),
            ("requires web, which is not built for linux/amd64", |d| {
                d["platforms"]["linux/amd64"]["absent"] = json!(["lib/web/"]);
            }),
            ("in both platforms and ended", |d| {
                d["ended"] = json!(["linux/386", "linux/amd64"]);
            }),
            ("unknown field", |d| {
                d["components"]["web"]["file"] = json!([])
            }),
        ];
        for (reason, change) in changes {
            let mut changed = definition();
            change(&mut changed);
            let error = parse(&changed).unwrap_err().to_string();
            assert!(error.contains(reason), "{reason}: {error}");
        }
    }

    #[test]
    fn programs_from_source_are_not_there() {
        let definition = parse(&definition()).unwrap();
        let check = |path: &str| definition.check_program_from_source(path, &entries(&TREE));
        assert_eq!(check("lib/plugins/other"), Ok(()));
        for (path, reason) in [
            // By its name, in a directory, and in no component.
            ("lib/plugins/extra", "the component extra lists it"),
            ("lib/web/program", "the component web lists it"),
            ("lib/plugins", "it is there"),
        ] {
            assert_eq!(check(path), Err(reason.to_owned()), "{path}");
        }
    }

    fn shipped() -> Definition {
        let file = "../../../packaging/oci/components.json";
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
        Definition::parse(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn the_shipped_definition_has_the_programs_of_the_policy() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../nd-manager/policy.json");
        let policy: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let definition = shipped();
        for program in policy["programs"].as_object().unwrap().values() {
            let path = program["path"].as_str().unwrap();
            if program["only_from_source"] == true {
                assert_eq!(definition.check_program_from_source(path, &[]), Ok(()));
                continue;
            }
            let there = entries(&[&format!("{path}*")]);
            for platform in definition.platforms.keys() {
                assert_eq!(
                    definition.check_program(platform, path, &there),
                    Ok(()),
                    "{path}"
                );
            }
        }
    }

    /// A directory counts as there with one file in it, and this one is what a browser asks for.
    #[test]
    fn the_shipped_definition_requires_a_dashboard() {
        let definition = shipped();
        let page = "usr/share/netdata/web/index.html";
        assert_eq!(definition.owner(page), Some((page, "dashboard")));
    }

    /// A new plugin or configuration file must need a decision, so these are never listed as a whole.
    #[test]
    fn the_shipped_definition_names_plugins() {
        let definition = shipped();
        for dir in [
            "usr/libexec/netdata/plugins.d/",
            "usr/lib/netdata/conf.d/",
            "usr/sbin/",
            "bin/",
        ] {
            let owner = definition.owner(&format!("{dir}new.plugin"));
            assert_eq!(owner, None, "{dir}");
        }
        assert_eq!(definition.platforms.len(), 3);
    }
}
