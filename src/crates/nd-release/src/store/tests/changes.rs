// SPDX-License-Identifier: GPL-3.0-or-later

//! What was chosen, and components that change between releases, as `nd-manager` goes through them.

use super::*;
use crate::document::Component;
use crate::release::{CarriedOver, Dropped, SelectError};

const GO: (&str, &str) = ("plugins.d/go.d.plugin", "go");
const SNMP: (&str, &str) = ("conf.d/snmp.conf", "snmp");
const PYTHON: (&str, &str) = ("plugins.d/python.d.plugin", "python");
const CHARTS: (&str, &str) = ("plugins.d/charts.d.plugin", "charts");
const PERL: (&str, &str) = ("plugins.d/perl.d.plugin", "perl");
const EBPF: (&str, &str) = ("plugins.d/ebpf.plugin", "ebpf");
const DOCKER: (&str, &str) = ("conf.d/docker.conf", "docker");

/// The second splits `go` and renames `python`. The third renames that again and merges `charts` into it, ends `perl`,
/// and has `ebpf` for other platforms only. The fourth is not for this platform any more.
pub static HISTORY: LazyLock<[Sample; 4]> = LazyLock::new(|| {
    let release = |version, trees: Trees, replaces: &[(&str, &[&str])], edit: fn(&mut Document)| {
        let agent: &[_] = &[("bin/netdata", version)];
        let trees: Vec<_> = [("agent", agent)].iter().chain(trees).copied().collect();
        sample_with(version, "v2.20.0", &trees, |document| {
            for (name, names) in replaces {
                component(document, name).replaces = set(names);
            }
            component(document, "docker").requires = set(&["go"]);
            edit(document);
        })
    };
    let first: Trees = &[
        ("go", &[GO, SNMP]),
        ("docker", &[DOCKER]),
        ("python", &[PYTHON]),
        ("charts", &[CHARTS]),
        ("perl", &[PERL]),
        ("ebpf", &[EBPF]),
    ];
    let second: Trees = &[
        ("go", &[GO]),
        ("snmp", &[SNMP]),
        ("docker", &[DOCKER]),
        ("scripts", &[PYTHON]),
        ("charts", &[CHARTS]),
        ("perl", &[PERL]),
        ("ebpf", &[EBPF]),
    ];
    let third: Trees = &[
        ("go", &[GO]),
        ("snmp", &[SNMP]),
        ("docker", &[DOCKER]),
        ("modules", &[PYTHON, CHARTS]),
        ("ebpf", &[EBPF]),
    ];
    let replaces: &[(&str, &[&str])] = &[
        ("snmp", &["go"]),
        ("modules", &["python", "scripts", "charts"]),
    ];
    [
        release("v2.20.0", first, &[], |_| {}),
        release(
            "v2.21.0",
            second,
            &[("snmp", &["go"]), ("scripts", &["python"])],
            |_| {},
        ),
        release("v2.22.0", third, replaces, |document| {
            document.retired = [("perl".into(), "Perl is gone.".into())].into();
            elsewhere(component(document, "ebpf"));
        }),
        release("v2.23.0", third, replaces, |document| {
            document.retired = [("perl".into(), "Perl is gone.".into())].into();
            elsewhere(component(document, "agent"));
            document.components.retain(|name, _| name == "agent");
        }),
    ]
});

fn component<'a>(document: &'a mut Document, name: &str) -> &'a mut Component {
    document.components.get_mut(name).unwrap()
}

/// Builds it for another platform only.
fn elsewhere(component: &mut Component) {
    let platforms = std::mem::take(&mut component.platforms).into_values();
    let other = || "linux/arm64".to_string().try_into().unwrap();
    component.platforms = platforms.map(|artifact| (other(), artifact)).collect();
}

/// The first release with these names, and nothing else.
fn installed(names: &[&str]) -> TempDir {
    let temp = tempdir();
    let first = &HISTORY[0];
    first.update(&mut open(temp.path()), names, UPDATE).unwrap();
    temp
}

fn carry_over(store: &Store, to: &Sample) -> std::result::Result<CarriedOver, SelectError> {
    let active = store.active().unwrap().unwrap();
    let chosen = store.chosen(&active.id).unwrap();
    to.release.carry_over(&chosen, &active, &amd64())
}

/// Goes to another release that is downloaded, forward or back. Returns what the administrator is told.
fn go_to(store: &mut Store, to: &Sample, wanted: Wanted) -> Vec<String> {
    store.check(&to.release, wanted).unwrap();
    let carried = carry_over(store, to).unwrap();
    let selection = to.release.select(&carried.chosen, &amd64()).unwrap();
    let id = store.install(&to.release, &selection, &to.layout).unwrap();
    store.activate(&id, &carried.chosen, wanted).unwrap();
    assert_eq!(active_in(store), Some((id, carried.chosen)));
    carried.dropped.iter().map(Dropped::to_string).collect()
}

fn go_back(store: &mut Store) {
    let target = store.rollback_target().unwrap().unwrap();
    let wanted = Wanted {
        channel: Channel::Stable,
        rollback: Some(target.build.version),
    };
    let chosen = store.chosen(&target.id).unwrap();
    store.activate(&target.id, &chosen, wanted).unwrap();
}

fn components(store: &Store) -> BTreeSet<String> {
    let active = store.active().unwrap().unwrap();
    active.components.into_keys().collect()
}

const ALL: &[&str] = &["charts", "docker", "ebpf", "perl", "python"];
const TOLD: [&str; 2] = [
    "'ebpf' is not built for linux/amd64",
    "'perl' has ended: Perl is gone.",
];

#[test]
fn an_installation_follows_its_components() {
    let [one, two, three, _] = &*HISTORY;
    let temp = installed(ALL);
    let path = temp.path();
    let mut store = open(path);
    assert_eq!(go_to(&mut store, two, UPDATE), [""; 0]);
    // `go` came along with `docker`, so nobody chose it or its new part.
    let second = two.active(&["charts", "docker", "ebpf", "perl", "scripts"]);
    assert_eq!(active_in(&store), second);
    assert!(components(&store).contains("go") && !components(&store).contains("snmp"));
    assert_eq!(go_to(&mut store, three, UPDATE), TOLD);
    let third = three.active(&["docker", "modules"]);
    assert_eq!(active_in(&store), third);
    drop(store);
    assert_invariants(path, &[one, two, three]);

    // What was dropped is there again after a rollback in the store, because it was chosen then.
    let mut store = open(path);
    go_back(&mut store);
    assert_eq!(active_in(&store), second);
    drop(store);
    assert_invariants(path, &[one, two, three]);
    // And forward again.
    assert_eq!(go_to(&mut open(path), three, UPDATE), TOLD);
    assert_eq!(active_in(&open(path)), third);
}

#[test]
fn versions_can_be_skipped_in_both_directions() {
    let [one, _, three, _] = &*HISTORY;
    let temp = installed(ALL);
    let mut store = open(temp.path());
    assert_eq!(go_to(&mut store, three, UPDATE), TOLD);
    assert_eq!(active_in(&store), three.active(&["docker", "modules"]));
    go_back(&mut store);
    assert_eq!(active_in(&store), one.active(ALL));

    // Downloaded, the first one gets what the third still knows of.
    go_to(&mut store, three, UPDATE);
    let id = three.id(&["docker", "modules"]);
    fs::remove_dir_all(temp.path().join(RELEASES).join(one.id(ALL).as_str())).unwrap();
    assert_eq!(go_to(&mut store, one, back_to(one)), [""; 0]);
    let back = one.active(&["charts", "docker", "python"]);
    assert_eq!(active_in(&store), back);
    drop(store);
    assert_invariants(temp.path(), &[one, three]);
    let previous = open(temp.path()).recover().unwrap().previous.unwrap();
    assert_eq!(
        (previous.release, previous.chosen),
        (id, set(&["docker", "modules"]))
    );
}

#[test]
fn a_split_keeps_all_files_and_a_refusal_lasts() {
    let [one, two, three, _] = &*HISTORY;
    let temp = installed(&["go"]);
    let mut store = open(temp.path());
    go_to(&mut store, two, UPDATE);
    assert_eq!(active_in(&store), two.active(&["go", "snmp"]));
    let tree = store.active().unwrap().unwrap().tree;
    assert!(tree.join(GO.0).exists() && tree.join(SNMP.0).exists());
    // Back to a downloaded one, both are one.
    fs::remove_dir_all(temp.path().join(RELEASES).join(one.id(&["go"]).as_str())).unwrap();
    go_to(&mut store, one, back_to(one));
    assert_eq!(active_in(&store), one.active(&["go"]));

    go_to(&mut store, two, UPDATE);
    two.update(&mut store, &["go"], UPDATE).unwrap();
    go_to(&mut store, three, UPDATE);
    assert_eq!(active_in(&store), three.active(&["go"]));
}

#[test]
fn a_platform_that_ended_changes_nothing() {
    let [one, _, _, four] = &*HISTORY;
    let temp = installed(ALL);
    let store = open(temp.path());
    store.check(&four.release, UPDATE).unwrap();
    let error = carry_over(&store, four).unwrap_err();
    assert!(matches!(error, SelectError::Unsupported { .. }), "{error}");
    assert_eq!(active_in(&store), one.active(ALL));
}

/// What was chosen and what is installed are two things: the components are the same here.
#[test]
fn the_choice_alone_can_change() {
    let [one, two, ..] = &*HISTORY;
    let temp = installed(&["docker"]);
    let path = temp.path();
    let mut store = open(path);
    let id = one.id(&["docker"]);
    assert_eq!(id, one.id(&["docker", "go"]));
    let count = |store: &mut Store, names: &[&str]| {
        journal::start(path);
        store.activate(&id, &set(names), UPDATE).unwrap();
        journal::stop().len()
    };
    let unchanged = count(&mut store, &["docker"]);
    assert!(count(&mut store, &["docker", "go"]) > unchanged);
    assert_eq!(active_in(&store), one.active(&["docker", "go"]));
    assert!(store.rollback_target().unwrap().is_none());

    // Now it matters for the update, and with it for the way back.
    go_to(&mut store, two, UPDATE);
    let second = two.active(&["docker", "go", "snmp"]);
    assert_eq!(active_in(&store), second);
    two.update(&mut store, &["docker", "snmp"], UPDATE).unwrap();
    assert_eq!(store.rollback_target().unwrap().unwrap().id, id);
    assert_eq!(store.chosen(&id).unwrap(), set(&["docker", "go"]));
    // Nor is a third release taken for one of these two.
    let third = one.install(&mut store, &["perl"]).unwrap();
    assert_eq!(store.chosen(&third).unwrap(), set(&["agent", "perl"]));
    assert_eq!(
        store.recover().unwrap().floor,
        Some("v2.20.0".parse().unwrap())
    );
    drop(store);
    assert_invariants(path, &[one, two]);
}

#[test]
fn a_choice_belongs_to_its_components() {
    let one = &HISTORY[0];
    let temp = installed(&["docker"]);
    let mut store = open(temp.path());
    let other = one.install(&mut store, &["go"]).unwrap();
    for (id, names) in [
        (&one.id(&["docker"]), &["go"][..]),
        (&one.id(&["docker"]), &["docker", "perl"]),
        (&one.id(&["docker"]), &["docker", "x"]),
        (&one.id(&["docker"]), &[]),
        (&other, &["docker"]),
    ] {
        match store.activate(id, &set(names), UPDATE) {
            Err(StoreError::OtherChoice(found)) => assert_eq!(found, *id),
            result => panic!("{names:?}: {result:?}"),
        }
        assert_eq!(active_in(&store), one.active(&["docker"]));
    }
    // Nobody recorded what this one was installed for.
    let names = store.chosen(&other).unwrap();
    assert_eq!(names, set(&["agent", "go"]));
    store.activate(&other, &names, UPDATE).unwrap();
    assert!(matches!(
        store.chosen(&HISTORY[1].id(&[])),
        Err(StoreError::NotInstalled(_))
    ));
}

#[test]
fn a_lost_choice_becomes_what_is_installed() {
    let [one, two, three, _] = &*HISTORY;
    let record: fn(&Path) = |path| fs::remove_file(path.join(STATE)).unwrap();
    let foreign: fn(&Path) = |path| {
        let empty = json(&State::new(Record::default(), None));
        fs::write(path.join(STATE), empty).unwrap();
    };
    for damage in [record, foreign] {
        let temp = installed(&["docker"]);
        let path = temp.path();
        go_to(&mut open(path), two, UPDATE);
        damage(path);
        let mut store = Store::repair(path, manager()).unwrap();
        let names = ["agent", "docker", "go"];
        assert_eq!(active_in(&store), two.active(&names));
        go_to(&mut store, three, UPDATE);
        assert_eq!(active_in(&store), three.active(&names));
        go_back(&mut store);
        drop(store);
        assert_invariants(path, &[one, two, three]);
    }

    // What the record still says is kept.
    let temp = installed(&["docker"]);
    drop(Store::repair(temp.path(), manager()).unwrap());
    assert_eq!(active_in(&open(temp.path())), one.active(&["docker"]));
}

/// The first release was updated to the third, and then an older package took over, which cannot read all of that one.
fn with_an_older_package() -> TempDir {
    let three = &HISTORY[2];
    let temp = installed(&["python", "docker"]);
    let path = temp.path();
    go_to(&mut open(path), three, UPDATE);
    let id = three.id(&["docker", "modules"]);
    let file = path.join(RELEASES).join(id.as_str()).join(DOCUMENT);
    let mut document: serde_json::Value =
        serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    document["minimum_manager"] = "v2.22.0".into();
    document["components"]["modules"]["later"] = 1.into();
    fs::write(&file, document.to_string()).unwrap();
    temp
}

#[test]
fn an_older_package_carries_the_choice_back() {
    let [one, _, three, _] = &*HISTORY;
    let temp = with_an_older_package();
    let path = temp.path();
    // A repair does not take it for damaged, nor its choice for a foreign one.
    let mut store = Store::repair(path, manager()).unwrap();
    assert_eq!(active_in(&store), three.active(&["docker", "modules"]));
    let carried = carry_over(&store, one).unwrap();
    assert_eq!(carried.chosen, set(&["charts", "docker", "python"]));
    go_back(&mut store);
    assert_eq!(active_in(&store), one.active(&["docker", "python"]));
}

#[test]
fn an_older_package_repairs_the_choice() {
    let temp = with_an_older_package();
    fs::remove_file(temp.path().join(STATE)).unwrap();
    let store = Store::repair(temp.path(), manager()).unwrap();
    let names = ["agent", "docker", "go", "modules"];
    assert_eq!(active_in(&store), HISTORY[2].active(&names));
}

#[test]
fn a_crash_while_components_change() {
    let [one, two, three, _] = &*HISTORY;
    let to_second = |store: &mut Store| {
        // After a crash it may be active already.
        go_to(store, two, UPDATE);
        Ok(())
    };
    crash_everywhere(
        |store| one.update(store, &["go", "python"], UPDATE).unwrap(),
        to_second,
        (one.active(&["go", "python"]), &[one]),
        (two.active(&["go", "scripts", "snmp"]), &[one, two]),
    );
    crash_everywhere(
        |store| {
            two.update(store, &["go", "snmp"], UPDATE).unwrap();
            three.update(store, &["docker", "snmp"], UPDATE).unwrap();
        },
        |store| {
            let id = two.id(&["go", "snmp"]);
            store.activate(&id, &store.chosen(&id)?, back_to(two))
        },
        (three.active(&["docker", "snmp"]), &[two, three]),
        (two.active(&["go", "snmp"]), &[two, three]),
    );
    let steps = crash_everywhere(
        |store| one.update(store, &["docker"], UPDATE).unwrap(),
        |store| one.update(store, &["docker", "go"], UPDATE),
        (one.active(&["docker"]), &[one]),
        (one.active(&["docker", "go"]), &[one]),
    );
    assert!(steps > 1, "{steps}");
}

/// The layout has only what the change needs, and the document comes from the store.
#[test]
fn a_component_is_added_without_the_document() {
    let two = &HISTORY[1];
    let temp = installed(&["docker"]);
    let mut store = open(temp.path());
    two.update(&mut store, &["docker"], UPDATE).unwrap();
    let id = store.active().unwrap().unwrap().id;
    let file = |name: &str| temp.path().join("releases").join(id.as_str()).join(name);

    // Whatever became of the signature: it was good when the release was installed.
    fs::write(file("release.sig"), "expired").unwrap();
    let release = store.release(&id).unwrap();
    assert_eq!(release.signed.document, two.release.signed.document);
    assert_eq!(release.signed.signature, b"expired");
    let chosen = set(&["docker", "snmp"]);
    let selection = release.select(&chosen, &amd64()).unwrap();
    let added = store.install(&release, &selection, &two.layout).unwrap();
    store.activate(&added, &chosen, UPDATE).unwrap();
    assert_eq!(active_in(&store), two.active(&["docker", "snmp"]));
    drop(store);

    let old = Store::open(temp.path(), "v2.0.0".parse().unwrap()).unwrap();
    assert!(matches!(
        old.release(&id),
        Err(StoreError::Document {
            source: DocumentError::ManagerTooOld { .. },
            ..
        })
    ));
    drop(old);
    let store = open(temp.path());
    for name in ["release.sig", "release.json"] {
        fs::remove_file(file(name)).unwrap();
        assert!(matches!(
            store.release(&id),
            Err(StoreError::DamagedRelease { path, .. }) if path == file(name)
        ));
    }
    assert!(matches!(
        store.release(&HISTORY[0].id(&["perl"])),
        Err(StoreError::NotInstalled(_))
    ));
}
