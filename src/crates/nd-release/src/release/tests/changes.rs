// SPDX-License-Identifier: GPL-3.0-or-later

//! What becomes of a choice when components change between releases.

use super::*;
use crate::builder::definition::Definition;
use crate::builder::history::{DEFINITION, Previous};
use proptest::prelude::*;
use serde_json::json;

type List<'a> = &'a [(&'a str, &'a [&'a str])];

/// Each component with what it replaces. A name that ends with `!` is not built for the system of these tests.
fn version(version: &str, list: List, retired: &[(&str, &str)]) -> Document {
    let mut document = document(version);
    let mut template = document.components["agent"].clone();
    template.install = Install::Manual;
    document.components.retain(|name, _| name == "agent");
    for (name, replaces) in list {
        let mut component = template.clone();
        component.replaces = set(replaces);
        if name.ends_with('!') {
            component.platforms.retain(|p, _| *p != amd64()[0]);
        }
        let name = name.trim_end_matches('!').to_owned();
        document.components.insert(name, component);
    }
    let retired = retired.iter().map(|(n, r)| (n.to_string(), r.to_string()));
    document.retired = retired.collect();
    document
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn amd64() -> [Platform; 1] {
    ["linux/amd64".to_string().try_into().unwrap()]
}

/// Without a signature, which is slow to make.
fn unsigned(document: &Document) -> Release {
    let data = serde_json::to_vec(document).unwrap();
    let document = Document::parse(&data, MANAGER.parse().unwrap()).unwrap();
    let signed = SignedDocument {
        document: data,
        signature: vec![],
    };
    Release { signed, document }
}

fn carry(
    from: &Document,
    to: &Document,
    chosen: &BTreeSet<String>,
) -> Result<CarriedOver, SelectError> {
    let origin = |c: &Component| Origin {
        replaces: c.replaces.clone(),
    };
    let components = from.components.iter();
    let active = components.map(|(n, c)| (n.clone(), origin(c))).collect();
    let release = unsigned(to);
    let carried = release.carry_over_from(chosen, from.build(), &active, &amd64())?;
    release.select(&carried.chosen, &amd64()).unwrap();
    Ok(carried)
}

/// Checks the names that are chosen afterwards, what the administrator is told, and what is new.
#[track_caller]
fn check(
    (from, to): (&Document, &Document),
    chosen: &[&str],
    expected: &[&str],
    dropped: &[&str],
    new: &[&str],
) {
    let carried = carry(from, to, &set(chosen)).unwrap();
    assert_eq!(carried.chosen, set(expected));
    let told: Vec<String> = carried.dropped.iter().map(Dropped::to_string).collect();
    assert_eq!(told, dropped);
    assert_eq!(carried.new, set(new), "new");
}

/// In the second, `go` is split and `python` renamed. In the third, that one is renamed again and takes `charts` in, `perl`
/// ends, and `ebpf` ends for one platform.
fn history() -> [Document; 3] {
    let first = [
        ("go", &[][..]),
        ("python", &[]),
        ("charts", &[]),
        ("perl", &[]),
        ("ebpf", &[]),
    ];
    let second = [
        ("go", &[][..]),
        ("snmp", &["go"]),
        ("scripts", &["python"]),
        ("charts", &[]),
        ("perl", &[]),
        ("ebpf", &[]),
    ];
    let third = [
        ("go", &[][..]),
        ("snmp", &["go"]),
        ("modules", &["python", "scripts", "charts"]),
        ("ebpf!", &[]),
        ("docker", &[]),
        ("arm-only!", &[]),
    ];
    [
        version("v2.14.0", &first, &[]),
        version("v2.15.0", &second, &[]),
        version("v2.16.0", &third, &[("perl", "Use 'go' instead.")]),
    ]
}

const PERL: &str = "'perl' has ended: Use 'go' instead.";
const EBPF: &str = "'ebpf' is not built for linux/amd64";

#[test]
fn components_change_on_the_way_forward() {
    let [one, two, three] = &history();
    let step = (one, two);
    check(step, &["go"], &["go", "snmp"], &[], &[]);
    check(step, &["python", "perl"], &["scripts", "perl"], &[], &[]);
    // A new name does not make a component new that nobody wanted.
    check(step, &[], &[], &[], &[]);

    let step = (two, three);
    check(step, &["scripts"], &["modules"], &[], &["docker"]);
    check(step, &["charts"], &["modules"], &[], &["docker"]);
    check(step, &["scripts", "charts"], &["modules"], &[], &["docker"]);
    check(step, &["perl"], &[], &[PERL], &["docker"]);
    check(step, &["ebpf"], &[], &[EBPF], &["docker"]);

    // A system that skipped the second one ends with the same.
    check(
        (one, three),
        &["ebpf", "go", "perl", "python"],
        &["go", "modules", "snmp"],
        &[EBPF, PERL],
        &["docker"],
    );
}

/// Every release repeats the split, but an administrator who has removed a part of it is not asked again.
#[test]
fn a_declined_part_does_not_come_back() {
    let [_, two, three] = &history();
    check((two, three), &["go"], &["go"], &[], &["docker"]);
    check((two, three), &["snmp"], &["snmp"], &[], &["docker"]);
    check((three, two), &["snmp"], &["snmp"], &[], &["perl"]);
}

#[test]
fn components_change_on_the_way_back() {
    let [one, two, three] = &history();
    let later = "the older release does not have 'docker'";
    // What was retired is there again, but nobody knows any more who had it.
    let new = &["perl"][..];
    check((three, two), &["modules"], &["charts", "scripts"], &[], new);
    check((three, one), &["modules"], &["charts", "python"], &[], new);
    check((three, one), &["go", "snmp"], &["go"], &[], new);
    check((three, one), &["snmp", "docker"], &["go"], &[later], new);
    check((two, one), &["snmp"], &["go"], &[], &[]);
    check((two, one), &["scripts"], &["python"], &[], &[]);
}

#[test]
fn files_move_between_components_that_stay() {
    let apart = version("v2.14.0", &[("a", &[]), ("b", &[])], &[]);
    let moved = version("v2.15.0", &[("a", &[]), ("b", &["a"])], &[]);
    check((&apart, &moved), &["a"], &["a", "b"], &[], &[]);
    check((&apart, &moved), &["b"], &["b"], &[], &[]);
    check((&moved, &apart), &["b"], &["a", "b"], &[], &[]);
    check((&moved, &apart), &["a"], &["a"], &[], &[]);

    // The rest of `a` follows, which the lists do not show.
    let merged = version("v2.16.0", &[("b", &["a"])], &[]);
    check((&moved, &merged), &["a"], &["b"], &[], &[]);
    check((&merged, &moved), &["b"], &["a", "b"], &[], &[]);

    // More of `a` came by way of `c`, which came and went in releases that this system skipped.
    let detour = version("v2.16.0", &[("a", &[]), ("b", &["a", "c"])], &[]);
    check((&moved, &detour), &["a"], &["a", "b"], &[], &[]);
    check((&detour, &moved), &["b"], &["a", "b"], &[], &[]);
}

#[test]
fn a_new_name_is_not_built_for_every_system() {
    let old = version("v2.14.0", &[("a", &[]), ("b", &[])], &[]);
    let new = version("v2.15.0", &[("a", &[]), ("c!", &["a", "b"])], &[]);
    let told = |name| format!("'c', which has files of '{name}', is not built for linux/amd64");
    check((&old, &new), &["a"], &["a"], &[&told("a")], &[]);
    check((&old, &new), &["b"], &[], &[&told("b")], &[]);
}

#[test]
fn what_comes_along_is_not_new() {
    let old = version("v2.14.0", &[("a", &[])], &[]);
    let mut new = version("v2.15.0", &[("a", &[]), ("b", &[]), ("c", &[])], &[]);
    new.components.get_mut("a").unwrap().requires = set(&["b"]);
    check((&old, &new), &["a"], &["a"], &[], &["c"]);
    check((&old, &new), &[], &[], &[], &["b", "c"]);
}

#[test]
fn a_name_without_an_explanation_is_an_error() {
    let [one, two, three] = &history();
    let unknown = |name: &str| Err(SelectError::Unknown(name.into()));
    let careless = version("v2.17.0", &[("snmp", &[])], &[]);
    assert_eq!(carry(two, &careless, &set(&["go"])), unknown("go"));
    // Nobody ever had it, so an older release does not explain it either.
    assert_eq!(carry(three, one, &set(&["x"])), unknown("x"));
    // Another build of the same version is not older unless it says so.
    let mut other = careless.clone();
    other.version = two.version;
    assert_eq!(carry(two, &other, &set(&["go"])), unknown("go"));
    other.created -= 1;
    let carried = carry(two, &other, &set(&["go"])).unwrap();
    let later = Dropped::Later {
        chosen: "go".into(),
    };
    assert_eq!(carried.dropped, [later]);
}

#[test]
fn a_platform_that_ended_is_told_from_other_errors() {
    let [_, two, three] = &history();
    let mut ended = three.clone();
    let agent = ended.components.get_mut("agent").unwrap();
    agent.platforms.retain(|p, _| *p != amd64()[0]);
    let unsupported = SelectError::Unsupported {
        platform: "linux/amd64".into(),
    };
    // Whatever else is wrong with the choice.
    for chosen in [&[][..], &["go"], &["ebpf"], &["x"]] {
        let chosen = set(chosen);
        assert_eq!(carry(two, &ended, &chosen).unwrap_err(), unsupported);
        let selected = unsigned(&ended).select(&chosen, &amd64());
        assert_eq!(selected.unwrap_err(), unsupported);
    }
    assert_eq!(
        unsupported.to_string(),
        "this release is not built for linux/amd64"
    );
    // Without the choice, this one can still be installed.
    let result = unsigned(three).select(&set(&["ebpf"]), &amd64());
    let not_built = SelectError::NotBuilt {
        component: "ebpf".into(),
        platform: "linux/amd64".into(),
    };
    assert_eq!(result.unwrap_err(), not_built);
}

/// The components of a release with their files and what they replace.
type Parts = BTreeMap<String, (BTreeSet<usize>, BTreeSet<String>)>;

/// How a publisher breaks the rules.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Slip {
    None,
    /// Lists do not tell where files came from.
    NoList,
    /// Lists do not have the names of the component before.
    ShortList,
    /// Files move a second time between the same two components.
    Again,
}

/// Changes components as `packaging/oci/README.md` asks for, or nearly so.
#[derive(Clone)]
struct Publisher {
    slip: Slip,
    parts: Parts,
    retired: BTreeMap<String, String>,
    names: usize,
}

impl Publisher {
    fn new() -> Self {
        let part = |i: usize| {
            (
                format!("c{i}"),
                ([3 * i, 3 * i + 1, 3 * i + 2].into(), set(&[])),
            )
        };
        Publisher {
            slip: Slip::None,
            parts: (0..4).map(part).collect(),
            retired: BTreeMap::new(),
            names: 4,
        }
    }

    fn name(&mut self) -> String {
        self.names += 1;
        format!("c{}", self.names - 1)
    }

    /// Gives files of one component to another, which may be new.
    fn give(&mut self, from: &str, to: &str, files: BTreeSet<usize>) {
        let (own, replaces) = self.parts.get_mut(from).unwrap();
        own.retain(|f| !files.contains(f));
        let mut names = replaces.clone();
        if self.slip == Slip::ShortList {
            names.clear();
        }
        names.insert(from.to_owned());
        if self.slip == Slip::NoList {
            names.clear();
        }
        names.remove(to);
        let (theirs, replaces) = self.parts.entry(to.to_owned()).or_default();
        theirs.extend(files);
        replaces.extend(names);
    }

    fn change(&mut self, kind: u8, one: prop::sample::Index, two: prop::sample::Index) {
        let names: Vec<String> = self.parts.keys().cloned().collect();
        let (one, two) = (one.get(&names), two.get(&names));
        let files = self.parts[one].0.clone();
        let is_new = self.slip == Slip::Again || !self.parts[two].1.contains(one);
        let some: BTreeSet<usize> = files.iter().copied().take(files.len() / 2).collect();
        match kind {
            // Renamed.
            0 => {
                let new = self.name();
                self.give(one, &new, files);
                self.parts.remove(one);
            }
            // Split, and goes on.
            1 if !some.is_empty() => {
                let new = self.name();
                self.give(one, &new, some);
            }
            // Split, and ends.
            2 if !some.is_empty() => {
                let (new, other) = (self.name(), self.name());
                self.give(one, &new, some);
                let rest = self.parts[one].0.clone();
                self.give(one, &other, rest);
                self.parts.remove(one);
            }
            // Merged into another. No list would grow the second time, so nobody would notice.
            3 if one != two && is_new => {
                self.give(one, two, files);
                self.parts.remove(one);
            }
            // Files move.
            4 if one != two && is_new => self.give(one, two, some),
            5 => {
                let (_, mut names) = self.parts.remove(one).unwrap();
                names.insert(one.clone());
                for name in names {
                    let goes_on = |(n, (_, r)): (&String, &(_, BTreeSet<String>))| {
                        *n == name || r.contains(&name)
                    };
                    if !self.parts.iter().any(goes_on) {
                        self.retired.insert(name, "It is gone.".into());
                    }
                }
            }
            _ => {
                let new = self.name();
                let file = 3 * self.names;
                self.parts.insert(new, ([file].into(), set(&[])));
            }
        }
    }

    fn release(&self, minor: usize) -> Document {
        let mut document = version(&format!("v2.{minor}.0"), &[], &[]);
        for (name, (_, replaces)) in &self.parts {
            let mut component = document.components["agent"].clone();
            component.install = Install::Manual;
            component.replaces = replaces.clone();
            document.components.insert(name.clone(), component);
        }
        document.retired = self.retired.clone();
        document
    }
}

/// The definition that a release with these parts was made with.
fn definition(parts: &Parts) -> Vec<u8> {
    let platforms = document("v2.14.0").components["agent"].platforms.clone();
    let platforms: BTreeMap<_, _> = platforms
        .into_keys()
        .map(|p| (p, json!({ "absent": [] })))
        .collect();
    let mut components = json!({
        "agent": { "description": "Agent", "install": "required", "files": ["agent"] },
    });
    for (name, (files, replaces)) in parts {
        // The builder does not allow components without files. A publisher would rather end them.
        let none = files.is_empty().then(|| format!("{name}-none"));
        let files = files.iter().map(|f| format!("f{f}")).chain(none);
        components[name] = json!({
            "description": name,
            "install": "manual",
            "replaces": replaces,
            "files": files.collect::<Vec<_>>(),
        });
    }
    let definition = json!({
        "minimum_manager": MANAGER,
        "oldest_rollback": MANAGER,
        "platforms": platforms,
        "components": components,
    });
    serde_json::to_vec(&definition).unwrap()
}

/// What the builder has against the second of two releases.
fn objections((from, had): (&Document, &Parts), (to, has): (&Document, &Parts)) -> Vec<String> {
    let mut from = from.clone();
    let old = definition(had);
    let digest = Digest::of(&old).to_string();
    from.annotations.insert(DEFINITION.into(), digest);
    let previous = Previous::new(&serde_json::to_vec(&from).unwrap(), &old).unwrap();
    let new = Definition::parse(&definition(has)).unwrap();
    let mut problems = previous.check(to, &new);
    let files: Vec<String> = has
        .values()
        .flat_map(|(f, _)| f)
        .map(|f| format!("f{f}"))
        .collect();
    let (moved, unclear) = previous.moved(to, &new, &amd64()[0], &files);
    assert!(unclear.is_empty());
    problems.extend(moved);
    problems
}

fn files(parts: &Parts, names: &BTreeSet<String>) -> BTreeSet<usize> {
    names.iter().flat_map(|n| parts[n].0.clone()).collect()
}

type History = Vec<(Document, Parts)>;

/// Whichever releases a system skips on the way there or back: it keeps every file it has that the other release has too.
fn loses_nothing(history: &History, chosen: u64) -> Result<(), TestCaseError> {
    for (from, had) in history {
        let names = had.keys().enumerate();
        let chosen = names
            .filter(|(i, _)| chosen >> i & 1 == 1)
            .map(|(_, n)| n.clone())
            .collect();
        for (to, has) in history {
            let carried = carry(from, to, &chosen).unwrap();
            let all = has.keys().cloned().collect();
            let kept = files(has, &carried.chosen);
            let lost: Vec<usize> = (&files(had, &chosen) & &files(has, &all))
                .difference(&kept)
                .copied()
                .collect();
            prop_assert!(
                lost.is_empty(),
                "{} to {}: {lost:?}",
                from.version,
                to.version
            );
            if from.version == to.version {
                prop_assert_eq!(&carried.chosen, &chosen);
            }
        }
    }
    Ok(())
}

fn change() -> impl Strategy<Value = (u8, prop::sample::Index, prop::sample::Index)> {
    (
        0..7u8,
        any::<prop::sample::Index>(),
        any::<prop::sample::Index>(),
    )
}

proptest! {
    /// Whatever a publisher does within the rules. The builder has nothing against it.
    #[test]
    fn no_file_is_lost(
        changes in prop::collection::vec(change(), 1..8),
        chosen in any::<u64>(),
    ) {
        let mut publisher = Publisher::new();
        let mut history = vec![(publisher.release(10), publisher.parts.clone())];
        for (minor, (kind, one, two)) in changes.into_iter().enumerate() {
            if publisher.parts.is_empty() {
                break;
            }
            publisher.change(kind, one, two);
            history.push((publisher.release(11 + minor), publisher.parts.clone()));
        }
        for step in history.windows(2) {
            let [(from, had), (to, has)] = step else { unreachable!() };
            prop_assert_eq!(objections((from, had), (to, has)), [""; 0]);
        }
        loses_nothing(&history, chosen)?;
    }

    /// Whatever a publisher does, if only what the builder accepts gets released.
    #[test]
    fn the_builder_finds_what_would_be_lost(
        changes in prop::collection::vec((change(), 0..4usize), 1..8),
        chosen in any::<u64>(),
    ) {
        let mut publisher = Publisher::new();
        let mut history = vec![(publisher.release(10), publisher.parts.clone())];
        for (minor, ((kind, one, two), slip)) in changes.into_iter().enumerate() {
            if publisher.parts.is_empty() {
                break;
            }
            let mut next = publisher.clone();
            next.slip = [Slip::None, Slip::NoList, Slip::ShortList, Slip::Again][slip];
            next.change(kind, one, two);
            let release = (next.release(11 + minor), next.parts.clone());
            let (from, had) = history.last().unwrap();
            if objections((from, had), (&release.0, &release.1)).is_empty() {
                publisher = next;
                history.push(release);
            }
        }
        loses_nothing(&history, chosen)?;
    }
}
