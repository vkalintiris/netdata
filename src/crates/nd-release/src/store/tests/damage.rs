// SPDX-License-Identifier: GPL-3.0-or-later

//! Files that were changed or lost, full disks, and packages that were replaced by older ones.

use super::*;
use crate::sys::fault::when_possible;
use serde_json::{Value, json};

/// The first two versions installed, the second one active, with the plugins.
fn prepared() -> TempDir {
    let [one, two, _] = &*SAMPLES;
    let temp = tempdir();
    let mut store = open(temp.path());
    one.update(&mut store, &[], UPDATE).unwrap();
    two.update(&mut store, &["plugins"], UPDATE).unwrap();
    temp
}

fn repaired(path: &Path) -> Store {
    Store::repair(path, manager()).unwrap()
}

fn floor(store: &Store) -> Option<Version> {
    store.read_state().unwrap().unwrap().now.floor
}

fn version(text: &str) -> Option<Version> {
    Some(text.parse().unwrap())
}

fn is_damaged<T>(result: Result<T>, file: &str, reason: &str) {
    match result.map(drop) {
        Err(e @ StoreError::Damaged { .. }) => {
            let text = e.to_string();
            assert!(
                text.contains("repair the installation"),
                "it does not say what to do: {text}"
            );
            assert!(text.contains(file) && text.contains(reason), "{text}");
        }
        other => panic!("{file}, {reason}: {other:?}"),
    }
}

fn release_path(path: &Path, id: &ReleaseId) -> PathBuf {
    path.join(RELEASES).join(id.as_str())
}

/// Changes the document of an installed release.
fn edit(path: &Path, id: &ReleaseId, edit: impl FnOnce(&mut Value)) {
    let file = release_path(path, id).join(DOCUMENT);
    let mut document = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    edit(&mut document);
    fs::write(&file, document.to_string()).unwrap();
}

#[test]
fn a_missing_record_is_damage() {
    let [one, two, three] = &*SAMPLES;
    let record = |temp: &TempDir| fs::remove_file(temp.path().join(STATE)).unwrap();
    // It exists from the start.
    let temp = tempdir();
    drop(open(temp.path()));
    assert!(temp.path().join(STATE).exists());
    // Nothing is lost with it if there is nothing else.
    record(&temp);
    drop(open(temp.path()));

    // An archive is enough to know that it was there.
    let mut store = open(temp.path());
    one.install(&mut store, &[]).unwrap();
    drop(store);
    record(&temp);
    is_damaged(Store::open(temp.path(), manager()), STATE, "it is missing");
    fs::remove_dir_all(release_path(temp.path(), &one.id(&[]))).unwrap();
    is_damaged(Store::open(temp.path(), manager()), STATE, "it is missing");
    // And so is a release.
    let temp = prepared();
    record(&temp);
    fs::remove_file(temp.path().join(CURRENT)).unwrap();
    for name in names(&temp.path().join(COMPONENTS)) {
        fs::remove_dir_all(temp.path().join(COMPONENTS).join(name)).unwrap();
    }
    is_damaged(Store::open(temp.path(), manager()), STATE, "it is missing");

    let temp = prepared();
    three
        .update(&mut open(temp.path()), &[], UPDATE)
        .expect("the floor is now that of the third");
    record(&temp);
    is_damaged(Store::open(temp.path(), manager()), STATE, "it is missing");
    // The Agent still starts.
    assert_eq!(active(temp.path()), Some(three.id(&[])));
    // Removing the link too, as an administrator might, does not make the store forget.
    fs::remove_file(temp.path().join(CURRENT)).unwrap();
    is_damaged(Store::open(temp.path(), manager()), STATE, "it is missing");

    let mut store = repaired(temp.path());
    assert!(store.active().unwrap().is_none());
    assert_eq!(floor(&store), version("v2.13.0"));
    assert!(matches!(
        store.activate(&one.id(&[]), &set(&[]), back_to(one)),
        Err(StoreError::Refused(Refused::BelowFloor { .. }))
    ));
    store
        .activate(&two.id(&["plugins"]), &set(&["plugins"]), UPDATE)
        .unwrap();
}

#[test]
fn an_unreadable_record_is_repaired() {
    let [one, two, three] = &*SAMPLES;
    // One release that is not installed any more had a floor higher than all others.
    let record = |floor: &str| {
        let previous = one.id(&[]);
        json!({
            "format": 1,
            "now": {
                "chosen": ["floor"],
                "previous": {"release": previous.as_str(), "chosen": []},
                "floor": floor,
            },
            "pending": null
        })
    };
    let valid = record("v2.12.5").to_string();
    let cut = valid.find("v2.12.5\"").unwrap() + 8;
    let mut extended = record("v2.12.5");
    extended["now"]["other"] = json!(1);
    for (text, reason, expected) in [
        (String::new(), "EOF", "v2.11.0"),
        ("{".into(), "EOF", "v2.11.0"),
        ("\0\0\0\0".into(), "expected value", "v2.11.0"),
        ("[]".into(), "invalid", "v2.11.0"),
        // The floor is before the damage.
        (valid[..cut].into(), "EOF", "v2.12.5"),
        // It is cut in the middle, so nobody knows what it was.
        (valid[..cut - 1].into(), "EOF", "v2.11.0"),
        (extended.to_string(), "unknown field `other`", "v2.12.5"),
        (record("2").to_string(), "is not a version", "v2.11.0"),
        // Never lower than what is installed.
        (
            extended.to_string().replace("v2.12.5", "v2.1.0"),
            "unknown field",
            "v2.11.0",
        ),
    ] {
        let temp = prepared();
        fs::write(temp.path().join(STATE), &text).unwrap();
        is_damaged(Store::open(temp.path(), manager()), STATE, reason);
        let store = repaired(temp.path());
        assert_eq!(floor(&store), version(expected), "{text}");
        assert_eq!(store.active().unwrap().unwrap().id, two.id(&["plugins"]));
        // Which one was active before is not certain.
        assert!(store.rollback_target().unwrap().is_none());
        drop(store);
        three.update(&mut open(temp.path()), &[], UPDATE).unwrap();
    }

    // Not a file at all.
    let temp = prepared();
    fs::remove_file(temp.path().join(STATE)).unwrap();
    symlink("/etc/passwd", temp.path().join(STATE)).unwrap();
    is_damaged(
        Store::open(temp.path(), manager()),
        STATE,
        "Invalid argument",
    );
    drop(repaired(temp.path()));
    assert_invariants(temp.path(), &[one, two]);
}

#[test]
fn the_floor_of_a_pending_change_counts() {
    let [_, two, three] = &*SAMPLES;
    let pending = |temp: &TempDir| {
        let mut store = open(temp.path());
        let id = three.install(&mut store, &[]).unwrap();
        let now = store.recover().unwrap();
        let then = Record {
            chosen: set(&[]),
            previous: Some(Previous {
                release: two.id(&["plugins"]),
                chosen: set(&["plugins"]),
            }),
            floor: version("v2.13.0"),
        };
        let pending = Pending { release: id, then };
        store.write_state(&State::new(now, Some(pending))).unwrap();
    };
    // Whether it became active cannot be told.
    let temp = prepared();
    pending(&temp);
    fs::remove_file(temp.path().join(CURRENT)).unwrap();
    symlink("x", temp.path().join(CURRENT)).unwrap();
    assert_eq!(floor(&repaired(temp.path())), version("v2.13.0"));
    // It did not.
    let temp = prepared();
    pending(&temp);
    let store = repaired(temp.path());
    assert_eq!(floor(&store), version("v2.11.0"));
    assert!(store.rollback_target().unwrap().is_some());
    // It did, although it is gone.
    let temp = prepared();
    pending(&temp);
    fs::remove_file(temp.path().join(CURRENT)).unwrap();
    symlink(target(&three.id(&[])), temp.path().join(CURRENT)).unwrap();
    fs::remove_dir_all(release_path(temp.path(), &three.id(&[]))).unwrap();
    assert_eq!(floor(&repaired(temp.path())), version("v2.13.0"));
}

#[test]
fn a_target_that_is_gone_is_forgotten() {
    let one = &SAMPLES[0];
    let temp = prepared();
    fs::remove_dir_all(release_path(temp.path(), &one.id(&[]))).unwrap();
    assert!(matches!(
        open(temp.path()).rollback_target(),
        Err(StoreError::NotInstalled(id)) if id == one.id(&[])
    ));
    assert!(repaired(temp.path()).rollback_target().unwrap().is_none());
}

/// Someone wrote a record by hand, or took that of an empty store.
#[test]
fn the_active_release_was_active() {
    let temp = prepared();
    let empty = super::json(&State::new(Record::default(), None));
    fs::write(temp.path().join(STATE), empty).unwrap();
    assert_eq!(floor(&repaired(temp.path())), version("v2.11.0"));
}

#[test]
fn a_repair_changes_nothing_that_is_right() {
    let temp = prepared();
    let before = read_tree(temp.path());
    drop(repaired(temp.path()));
    assert_eq!(read_tree(temp.path()), before);

    // A later version of the package wrote it, which is not damage.
    fs::write(temp.path().join(STATE), r#"{"format":2}"#).unwrap();
    for result in [
        Store::open(temp.path(), manager()),
        Store::repair(temp.path(), manager()),
    ] {
        assert!(matches!(result, Err(StoreError::TooNew(_))));
    }
    // Nor is a repair a way around the lock.
    let store = prepared();
    let _open = open(store.path());
    assert!(matches!(
        Store::repair(store.path(), manager()),
        Err(StoreError::Locked)
    ));
}

#[test]
fn a_link_that_leads_nowhere_is_repaired() {
    let [one, two, _] = &*SAMPLES;
    let id = two.id(&["plugins"]);
    for link in [
        "/etc",
        "releases",
        "releases/../../etc/tree",
        "releases//x/tree",
        target(&id).to_str().unwrap(),
    ] {
        let temp = prepared();
        let reason = if link == target(&id).to_str().unwrap() {
            fs::remove_dir_all(release_path(temp.path(), &id)).unwrap();
            "is not there"
        } else {
            "which is not a release"
        };
        fs::remove_file(temp.path().join(CURRENT)).unwrap();
        symlink(link, temp.path().join(CURRENT)).unwrap();
        is_damaged(Store::open(temp.path(), manager()), CURRENT, reason);
        is_damaged(Store::read_active(temp.path(), manager()), CURRENT, reason);

        let mut store = repaired(temp.path());
        assert!(store.active().unwrap().is_none());
        assert_eq!(floor(&store), version("v2.11.0"), "the record was intact");
        assert_eq!(store.read_state().unwrap().unwrap().now.previous, None);
        store.activate(&one.id(&[]), &set(&[]), UPDATE).unwrap();
        drop(store);
        assert_invariants(temp.path(), &[one, two]);
    }

    // With the record, the only trace of a release that is gone is its name.
    let temp = prepared();
    fs::remove_dir_all(release_path(temp.path(), &id)).unwrap();
    fs::remove_file(temp.path().join(STATE)).unwrap();
    assert_eq!(floor(&repaired(temp.path())), version("v2.13.0"));
}

#[test]
fn a_damaged_release_is_replaced() {
    let [one, two, _] = &*SAMPLES;
    let id = two.id(&["plugins"]);
    type Damage = fn(&Path);
    let damages: [(&str, Damage); 5] = [
        (DOCUMENT, |dir| fs::write(dir.join(DOCUMENT), "{").unwrap()),
        (DOCUMENT, |dir| fs::remove_file(dir.join(DOCUMENT)).unwrap()),
        (SELECTED, |dir| fs::write(dir.join(SELECTED), "").unwrap()),
        (SELECTED, |dir| {
            let file = File::create(dir.join(SELECTED)).unwrap();
            file.set_len(MAX_STATE_SIZE + 1).unwrap();
        }),
        (TREE, |dir| fs::remove_dir_all(dir.join(TREE)).unwrap()),
    ];
    for (file, damage) in damages {
        let temp = prepared();
        damage(&release_path(temp.path(), &id));
        let is_damaged = |result: Result<()>| match result {
            Err(e @ StoreError::DamagedRelease { .. }) => {
                let text = e.to_string();
                assert!(text.contains(file), "{text}");
                assert!(text.contains("install this release again"), "{text}");
            }
            other => panic!("{file}: {other:?}"),
        };
        is_damaged(Store::read_active(temp.path(), manager()).map(drop));
        let mut store = open(temp.path());
        is_damaged(store.activate(&one.id(&[]), &set(&[]), back_to(one)));
        // The active one is not touched without a repair.
        is_damaged(two.install(&mut store, &["plugins"]).map(drop));
        drop(store);

        let mut store = repaired(temp.path());
        assert!(store.active().unwrap().is_none());
        assert_eq!(floor(&store), version("v2.11.0"));
        is_damaged(store.activate(&id, &set(&["plugins"]), UPDATE));
        two.update(&mut store, &["plugins"], UPDATE).unwrap();
        drop(store);
        assert_invariants(temp.path(), &[one, two]);
    }

    // Without the record too, the version of an unreadable document has to do.
    let temp = prepared();
    fs::write(release_path(temp.path(), &id).join(DOCUMENT), "{").unwrap();
    fs::remove_file(temp.path().join(STATE)).unwrap();
    assert_eq!(floor(&repaired(temp.path())), version("v2.13.0"));
}

/// Nothing that takes space succeeds, from each step of an activation on.
#[test]
fn a_full_disk_can_be_cleared() {
    let [one, two, three] = &*SAMPLES;
    let (mut before, mut after) = (0, 0);
    for step in 0.. {
        let temp = tempdir();
        let path = temp.path();
        let mut store = open(path);
        one.update(&mut store, &["plugins"], UPDATE).unwrap();
        two.update(&mut store, &[], UPDATE).unwrap();
        let id = three.install(&mut store, &[]).unwrap();
        let result = match inject(step, Mode::Full, || store.activate(&id, &set(&[]), UPDATE)) {
            Outcome::Finished(_) => break,
            Outcome::Failed(result) => result,
            Outcome::Crashed => unreachable!(),
        };
        drop(store);
        let switched = active(path) == Some(id.clone());
        assert_eq!(result.is_ok(), switched, "step {step}: {result:?}");

        let was_pending = inject(0, Mode::Full, || {
            let mut store = open(path);
            let pending = store.read_state().unwrap().unwrap().pending.is_some();
            store.check(&three.release, UPDATE).unwrap();
            store.prune(&[]).unwrap();
            assert!(store.rollback_target().unwrap().is_some());
            pending
        });
        let Outcome::Failed(was_pending) = was_pending else {
            unreachable!()
        };
        let mut expected = vec![two.id(&[])];
        if switched {
            after += usize::from(was_pending);
            expected.push(id);
        } else {
            before += usize::from(was_pending);
            expected.push(one.id(&["plugins"]));
        }
        expected.sort();
        assert!(open(path).releases().unwrap().into_iter().eq(expected));
        let was_active = if switched {
            &[one, two, three][..]
        } else {
            &[one, two]
        };
        assert_invariants(path, was_active);
    }
    assert!(before > 0 && after > 0, "{before} {after}");
}

#[test]
fn a_new_store_needs_its_record() {
    let temp = tempdir();
    let result = inject(0, Mode::Full, || {
        Store::open(&temp.path().join("store"), manager())
    });
    match result {
        Outcome::Failed(Err(StoreError::Io(e))) => assert!(e.is(Errno::NOSPC), "{e}"),
        _ => panic!("it opened"),
    }
}

/// The package goes back first, and the active release needs the newer one.
#[test]
fn a_release_starts_with_an_older_package() {
    let [one, two, three] = &*SAMPLES;
    let temp = tempdir();
    let path = temp.path();
    let mut store = open(path);
    one.update(&mut store, &[], UPDATE).unwrap();
    two.update(&mut store, &[], UPDATE).unwrap();
    drop(store);
    let old: Version = "v2.12.0".parse().unwrap();
    edit(path, &one.id(&[]), |d| {
        d["minimum_manager"] = json!("v2.12.0")
    });
    // It has things that the older package does not know.
    edit(path, &two.id(&[]), |document| {
        document["later"] = json!(1);
        document["components"]["agent"]["install"] = json!("later");
        document["policy"] = json!({"programs": {}, "later": 1});
    });

    let release = Store::read_active(path, old).unwrap().unwrap();
    assert_eq!(release.id, two.id(&[]));
    assert_eq!(release.needs_manager.as_deref(), Some("v2.13.0"));
    assert_eq!(release.policy.get(), r#"{"later":1,"programs":{}}"#);
    assert_eq!(release.build.version.to_string(), "v2.13.0");
    let current = Store::read_active(path, manager()).unwrap().unwrap();
    assert_eq!(current.needs_manager, None);

    // It cannot be activated again, but left.
    let mut store = Store::open(path, old).unwrap();
    assert_eq!(store.rollback_target().unwrap().unwrap().id, one.id(&[]));
    store.check(&three.release, UPDATE).unwrap();
    store
        .activate(&one.id(&[]), &set(&[]), back_to(one))
        .unwrap();
    assert!(store.rollback_target().unwrap().is_none(), "it is newer");
    let result = store.activate(&two.id(&[]), &set(&[]), UPDATE);
    let Err(StoreError::Document { source, .. }) = result else {
        panic!("{result:?}");
    };
    assert!(matches!(source, DocumentError::ManagerTooOld { .. }));
}

#[test]
fn a_document_of_an_unknown_format_is_not_used() {
    let two = &SAMPLES[1];
    let id = two.id(&["plugins"]);
    let temp = prepared();
    edit(temp.path(), &id, |document| document["format"] = json!(2));
    let is_unknown = |result: Result<Option<Installed>>| match result {
        Err(e @ StoreError::Document { .. }) => {
            assert!(
                e.to_string().contains("update the 'netdata' package"),
                "{e}"
            );
        }
        other => panic!("{other:?}"),
    };
    is_unknown(Store::read_active(temp.path(), manager()));
    // A repair cannot help, and does not take the release for damaged.
    is_unknown(repaired(temp.path()).active());
    fs::remove_file(temp.path().join(STATE)).unwrap();
    let store = repaired(temp.path());
    is_unknown(store.active());
    assert_eq!(floor(&store), version("v2.13.0"));
}

#[test]
fn the_agent_starts_only_from_what_is_on_disk() {
    let temp = prepared();
    let read = |errno| {
        let result = inject(0, Mode::Error(errno), || {
            Store::read_active(temp.path(), manager())
        });
        match result {
            Outcome::Failed(result) => result.map(|r| r.is_some()),
            _ => panic!("nothing was flushed"),
        }
    };
    match read(Errno::IO) {
        Err(StoreError::Io(e)) => assert!(e.is(Errno::IO)),
        other => panic!("{other:?}"),
    }
    // What a read-only file system answers. Nothing on it can be lost.
    assert!(read(Errno::ROFS).unwrap());
    assert!(read(Errno::INVAL).unwrap());
}

#[test]
fn an_update_while_the_agent_starts() {
    let two = &SAMPLES[1];
    let temp = prepared();
    let path = temp.path().to_owned();
    // The link was read, and then its release goes.
    when_possible(move || {
        let three = &SAMPLES[2];
        let mut store = open(&path);
        three.update(&mut store, &[], UPDATE).unwrap();
        let id = two.id(&["plugins"]);
        fs::remove_dir_all(release_path(&path, &id)).unwrap();
    });
    assert_eq!(active(temp.path()), Some(SAMPLES[2].id(&[])));
}

#[test]
fn changed_files_are_found() {
    let two = &SAMPLES[1];
    let id = two.id(&["plugins"]);
    let temp = prepared();
    let tree = temp.path().join(target(&id));
    let store = open(temp.path());
    assert_eq!(store.verify(&id).unwrap(), []);
    assert!(matches!(
        store.verify(&two.id(&[])),
        Err(StoreError::NotInstalled(_))
    ));

    let set_mode = |path: &str, mode| {
        fs::set_permissions(tree.join(path), PermissionsExt::from_mode(mode)).unwrap();
    };
    fs::write(tree.join("usr/sbin/netdata"), "TWO").unwrap();
    set_mode("usr/libexec/plugins.d/apps.plugin", 0o4755);
    set_mode("usr/libexec", 0o775);
    fs::write(tree.join("usr/sbin/new"), "").unwrap();
    fs::create_dir_all(tree.join("etc/below")).unwrap();
    fs::remove_file(tree.join("usr/lib/go.d.conf")).unwrap();
    symlink("elsewhere", tree.join("usr/lib/go.d.conf")).unwrap();
    fs::remove_dir_all(tree.join("usr/lib/conf.d")).unwrap();
    fs::write(tree.join("usr/lib/conf.d"), "").unwrap();
    let changed = |path: &str| FileChange::Changed(path.into());
    assert_eq!(
        store.verify(&id).unwrap(),
        [
            changed("usr/lib/conf.d"),
            changed("usr/lib/go.d.conf"),
            changed("usr/libexec"),
            changed("usr/libexec/plugins.d/apps.plugin"),
            changed("usr/sbin/netdata"),
            FileChange::Missing("usr/lib/conf.d/go.d.conf".into()),
            FileChange::Added("etc".into()),
            FileChange::Added("usr/sbin/new".into()),
        ]
    );

    let list = release_path(temp.path(), &id).join(FILES);
    for (text, reason) in [
        ("file\tx\tusr\n", "line 1 is not an entry"),
        ("dir\t\tusr\nnode\t\tx\n", "line 2 is not an entry"),
        ("dir\t\tusr", "it ends early"),
    ] {
        fs::write(&list, text).unwrap();
        match store.verify(&id) {
            Err(StoreError::DamagedRelease {
                path,
                reason: found,
            }) => {
                assert!(path == list && found.contains(reason), "{found}");
            }
            other => panic!("{other:?}"),
        }
    }
}

/// Releases share the files of an archive, so a change in one of them is in all.
#[test]
fn a_changed_archive_is_unpacked_again() {
    let [one, two, three] = &*SAMPLES;
    let changes: [fn(&Path); 4] = [
        |file| fs::write(file, "xx").unwrap(),
        |file| fs::set_permissions(file, PermissionsExt::from_mode(0o666)).unwrap(),
        // An administrator's editor makes a new file, here in the archive itself.
        |file| fs::remove_file(file).unwrap(),
        |file| fs::write(file.with_extension("new"), "").unwrap(),
    ];
    for change in changes {
        let temp = tempdir();
        let path = temp.path();
        let mut store = open(path);
        one.update(&mut store, &["plugins"], UPDATE).unwrap();
        let archive = two.select(&["plugins"]).components()["plugins"].digest;
        let archive = path.join(COMPONENTS).join(archive.hex()).join(TREE);
        change(&archive.join(PLUGINS[0].0));
        let old = read_tree(&path.join(target(&one.id(&["plugins"]))));

        let id = two.install(&mut store, &["plugins"]).unwrap();
        assert_eq!(store.verify(&id).unwrap(), []);
        assert_eq!(read_tree(&archive), two.trees["plugins"]);
        // The release that runs keeps the files it has.
        assert_eq!(read_tree(&path.join(target(&one.id(&["plugins"])))), old);
        store.activate(&id, &set(&["plugins"]), UPDATE).unwrap();
        // The next one shares the new files.
        let next = three.install(&mut store, &["plugins"]).unwrap();
        let inode = |id| {
            let file = path.join(target(id)).join(PLUGINS[0].0);
            file.metadata().unwrap().ino()
        };
        assert_eq!(inode(&id), inode(&next));
        // An administrator in trouble gets back, whatever the files are.
        store
            .activate(&one.id(&["plugins"]), &set(&["plugins"]), back_to(one))
            .unwrap();
    }
}

#[test]
fn a_changed_release_is_installed_again() {
    let [_, two, three] = &*SAMPLES;
    let id = two.id(&["plugins"]);
    let temp = prepared();
    let mut store = open(temp.path());
    let file = temp.path().join(target(&id)).join(PLUGINS[0].0);
    fs::write(&file, "changed").unwrap();
    // Not while it is active.
    two.install(&mut store, &["plugins"]).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "changed");
    three.update(&mut store, &[], UPDATE).unwrap();
    two.install(&mut store, &["plugins"]).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "go");
    assert_eq!(store.verify(&id).unwrap(), []);
}

/// A new copy is needed, and the download does not have it.
#[test]
fn a_changed_archive_stays_until_there_is_a_better_one() {
    let [one, two, _] = &*SAMPLES;
    let temp = tempdir();
    let mut store = open(temp.path());
    one.update(&mut store, &["plugins"], UPDATE).unwrap();
    let running = one.id(&["plugins"]);
    let file = temp.path().join(target(&running)).join(PLUGINS[0].0);
    fs::write(&file, "changed").unwrap();
    let layout = without_archives(two, &["plugins"]);
    let result = store.install(&two.release, &two.select(&["plugins"]), &layout.1);
    assert!(matches!(
        result,
        Err(StoreError::Layout { component, source: LayoutError::Missing { .. } }) if component == "plugins"
    ));
    assert_eq!(store.active().unwrap().unwrap().id, running);
    assert!(file.exists());
    two.update(&mut store, &["plugins"], UPDATE).unwrap();
}

/// A copy of the layout that lacks the archives of these components.
fn without_archives(sample: &Sample, names: &[&str]) -> (TempDir, Layout) {
    let temp = tempdir();
    let layout = temp.path().join("layout");
    let blobs = Path::new("blobs/sha256");
    fs::create_dir_all(layout.join(blobs)).unwrap();
    let from = sample._temp.path().join("layout");
    for file in ["oci-layout", "index.json"] {
        fs::copy(from.join(file), layout.join(file)).unwrap();
    }
    let selection = sample.select(&["plugins"]);
    let left_out: Vec<_> = names
        .iter()
        .map(|name| selection.components()[*name].digest.hex())
        .collect();
    for blob in super::names(&from.join(blobs)) {
        if !left_out.contains(&blob) {
            fs::copy(from.join(blobs).join(&blob), layout.join(blobs).join(&blob)).unwrap();
        }
    }
    let opened = Layout::open(&layout).unwrap();
    (temp, opened)
}

/// Whoever serves the downloads can withhold the last archive of every release.
#[test]
fn archives_of_failed_installations_do_not_pile_up() {
    let [one, two, three] = &*SAMPLES;
    let temp = tempdir();
    let mut store = open(temp.path());
    one.update(&mut store, &[], UPDATE).unwrap();
    let archives = |store: &Store| store.components.entries().unwrap().len();
    for sample in [two, three, two] {
        let (_copy, layout) = without_archives(sample, &["plugins"]);
        let selection = sample.select(&["plugins"]);
        for _ in 0..2 {
            let result = store.install(&sample.release, &selection, &layout);
            assert!(matches!(result, Err(StoreError::Layout { .. })));
            // That of the active release, and the one that was complete.
            assert_eq!(archives(&store), 2);
        }
    }
    // The next attempt uses it: the layout does not have it any more.
    let (_copy, layout) = without_archives(two, &["agent"]);
    let selection = two.select(&["plugins"]);
    store.install(&two.release, &selection, &layout).unwrap();
}

/// If it cannot be told what is needed, nothing is removed.
#[test]
fn unreadable_releases_do_not_lose_their_archives() {
    let [one, two, three] = &*SAMPLES;
    let temp = prepared();
    let list = release_path(temp.path(), &one.id(&[])).join(SELECTED);
    fs::write(&list, "{").unwrap();
    let before = read_tree(temp.path());
    let mut store = open(temp.path());
    match store.prune(&[]) {
        Err(StoreError::DamagedRelease { path, .. }) => assert_eq!(path, list),
        other => panic!("{other:?}"),
    }
    assert_eq!(read_tree(temp.path()), before);
    // It does not keep others from being installed.
    three.update(&mut store, &[], UPDATE).unwrap();
    for id in [one.id(&[]), two.id(&["plugins"])] {
        assert!(release_path(temp.path(), &id).join(TREE).exists());
    }
    assert_eq!(store.components.entries().unwrap().len(), 4);
    // It is not needed any more, so its damage does not matter.
    store.prune(&[]).unwrap();
}

#[test]
fn a_release_that_cannot_fit_is_not_begun() {
    let temp = tempdir();
    let mut builder = Builder::new(&temp.path().join("layout")).unwrap();
    let mut document = document("v2.14.0");
    let template = document.components["agent"].clone();
    let platform: Platform = "linux/amd64".to_string().try_into().unwrap();
    document.components.clear();
    // 2 TiB.
    for i in 0..256 {
        let name = format!("part-{i}");
        let mut component = template.clone();
        let artifact = builder.archive(&name, &platform, b"x", document::MAX_UNPACKED_SIZE, 1);
        component.platforms = [(platform.clone(), artifact.unwrap())].into();
        document.components.insert(name, component);
    }
    let sign = |data: &[u8]| builder::sign(&KEY, data);
    builder.finish(&document, sign).unwrap();
    let layout = Layout::open(&temp.path().join("layout")).unwrap();
    let signed = layout.signed_document(None).unwrap();
    let release = verify(&signed.document, signed.signature).unwrap();
    let selection = release.select(&BTreeSet::new(), &[platform]).unwrap();
    let mut store = open(&temp.path().join("store"));
    let result = store.install(&release, &selection, &layout);
    assert!(matches!(result, Err(StoreError::NoSpace { needed, .. }) if needed > 2 << 40));
}

/// A directory passes the setgid bit on to those made in it.
#[test]
fn the_store_does_not_inherit_its_mode() {
    let temp = tempdir();
    fs::set_permissions(temp.path(), PermissionsExt::from_mode(0o2755)).unwrap();
    let path = temp.path().join("store");
    drop(open(&path));
    for dir in ["", RELEASES, COMPONENTS] {
        let mode = path.join(dir).metadata().unwrap().mode();
        assert_eq!(mode & 0o7777, 0o755, "{dir:?}");
    }
}

/// The memory of a process looks like a file, and has nothing at its beginning.
#[test]
fn a_record_on_a_bad_block_is_damaged() {
    let process = Dir::open(Path::new("/proc/self")).unwrap();
    match read(&process, "mem", 10) {
        Err(StoreError::Damaged { reason, .. }) => {
            assert_eq!(reason, io::Error::from(Errno::IO).to_string());
        }
        other => panic!("{other:?}"),
    }
}

/// Changes a file of the plugins, which is the same one in the archive and in the release.
fn spoil(path: &Path) {
    let file = release_path(path, &SAMPLES[1].id(&["plugins"])).join(TREE);
    fs::write(file.join(PLUGINS[0].0), "spoiled").unwrap();
}

fn restore(path: &Path) -> Result<()> {
    let two = &SAMPLES[1];
    open(path).restore(&two.release, &two.select(&["plugins"]), &two.layout)
}

/// What the Agent finds: always a whole release, the spoiled one or the restored one.
fn assert_usable(path: &Path) -> bool {
    let two = &SAMPLES[1];
    assert_eq!(active(path), Some(two.id(&["plugins"])));
    let mut found = read_tree(&path.join(CURRENT).canonicalize().unwrap());
    let plugin = found.get_mut(Path::new(PLUGINS[0].0)).unwrap();
    let is_restored = plugin == "file go";
    *plugin = "file go".into();
    let whole: Files = two.trees.values().flat_map(Clone::clone).collect();
    assert_eq!(found, whole);
    is_restored
}

#[test]
fn the_active_release_is_restored_in_place() {
    let two = &SAMPLES[1];
    let mut restored = 0;
    for step in 0.. {
        let temp = prepared();
        let path = temp.path();
        spoil(path);
        journal::start(path);
        let outcome = inject(step, Mode::Crash, || restore(path));
        let journal = journal::stop();
        restored += usize::from(assert_usable(path));
        // Each change that a loss of power could undo, alone, and all of them.
        let unflushed = journal.unflushed(journal.len(), STAGING);
        let alone = unflushed.iter().map(|lost| BTreeSet::from([*lost]));
        for lost in alone.chain([unflushed.iter().copied().collect()]) {
            let after = tempdir();
            journal::write(&journal.image(journal.len(), &lost), after.path());
            assert_usable(after.path());
        }
        restore(path).unwrap();
        assert!(assert_usable(path), "step {step}");
        assert_eq!(open(path).verify(&two.id(&["plugins"])).unwrap(), []);
        if let Outcome::Finished(result) = outcome {
            result.unwrap();
            break;
        }
    }
    assert!(restored > 2, "{restored}");
}

#[test]
fn only_the_active_release_is_restored() {
    let [one, two, _] = &*SAMPLES;
    let temp = prepared();
    let mut store = open(temp.path());
    let result = store.restore(&one.release, &one.select(&[]), &one.layout);
    assert!(matches!(result, Err(StoreError::OtherChoice(id)) if id == one.id(&[])));
    let result = store.restore(&two.release, &one.select(&[]), &one.layout);
    assert!(result.is_err());
}

#[test]
fn what_an_installation_needs_is_known_before() {
    let [_, two, three] = &*SAMPLES;
    let temp = prepared();
    let names = |sample: &Sample| -> Vec<String> {
        let store = open(temp.path());
        let selection = sample.select(&["plugins"]);
        let missing = store.missing(&selection, |a| a.size).unwrap();
        missing.into_iter().map(|(name, _)| name.clone()).collect()
    };
    assert_eq!(names(two), [""; 0]);
    // The plugins are the same as before.
    assert_eq!(names(three), ["agent"]);
    spoil(temp.path());
    assert_eq!(names(two), ["plugins"]);

    let store = open(temp.path());
    let free = store.root.free_space().unwrap().bytes;
    let selection = three.select(&["plugins"]);
    match store.missing(&selection, |_| free) {
        Err(StoreError::NoSpace { needed, .. }) => assert!(needed > free),
        other => panic!("{other:?}"),
    }
}
