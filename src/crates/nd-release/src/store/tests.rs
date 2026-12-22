// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::builder::{self, Builder};
use crate::document::Platform;
use crate::document::tests::{MANAGER, document};
use crate::layout::SignedDocument;
use crate::release::tests::verify;
use crate::signature::tests::KEY;
use crate::sys::fault::{Mode, Outcome, inject};
use crate::sys::journal;
use crate::version::Channel;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::sync::LazyLock;
use tempfile::TempDir;

/// In memory, because the store flushes the whole file system.
fn tempdir() -> TempDir {
    let memory = Path::new("/dev/shm");
    let mut builder = tempfile::Builder::new();
    // Whatever the umask is.
    builder.permissions(PermissionsExt::from_mode(0o755));
    if memory.is_dir() {
        builder.tempdir_in(memory).unwrap()
    } else {
        builder.tempdir().unwrap()
    }
}

fn manager() -> Version {
    MANAGER.parse().unwrap()
}

const UPDATE: Wanted = Wanted {
    channel: Channel::Stable,
    rollback: None,
};

fn back_to(sample: &Sample) -> Wanted {
    Wanted {
        rollback: Some(sample.release.document().version),
        ..UPDATE
    }
}

type Files = BTreeMap<PathBuf, String>;

/// What a directory holds: contents of files, targets of links.
fn read_tree(root: &Path) -> Files {
    fn walk(root: &Path, dir: &Path, files: &mut Files) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            let name = path.strip_prefix(root).unwrap().to_owned();
            if meta.is_dir() {
                files.insert(name, "directory".into());
                walk(root, &path, files);
            } else if meta.is_symlink() {
                let target = fs::read_link(&path).unwrap();
                files.insert(name, format!("link {}", target.display()));
            } else {
                files.insert(
                    name,
                    format!("file {}", fs::read(&path).unwrap().escape_ascii()),
                );
            }
        }
    }
    let mut files = Files::new();
    walk(root, root, &mut files);
    files
}

/// A release in a layout, and what its installation has to look like.
struct Sample {
    release: Release,
    layout: Layout,
    trees: BTreeMap<String, Files>,
    _temp: TempDir,
}

type Trees<'a> = &'a [(&'a str, &'a [(&'a str, &'a str)])];

/// `-> x` as contents makes a link.
fn sample(version: &str, floor: &str, trees: Trees) -> Sample {
    sample_with(version, floor, trees, |_| {})
}

fn sample_with(
    version: &str,
    floor: &str,
    trees: Trees,
    edit: impl FnOnce(&mut Document),
) -> Sample {
    let temp = tempdir();
    let mut builder = Builder::new(&temp.path().join("layout")).unwrap();
    let mut document = document(version);
    document.oldest_rollback = floor.parse().unwrap();
    let template = document.components["agent"].clone();
    document.components.clear();
    let platform: Platform = "linux/amd64".to_string().try_into().unwrap();
    let mut expected = BTreeMap::new();
    for (name, files) in trees {
        let tree = temp.path().join(name);
        for (path, contents) in *files {
            let path = tree.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            match contents.strip_prefix("-> ") {
                Some(target) => symlink(target, path).unwrap(),
                None => fs::write(path, contents).unwrap(),
            }
        }
        expected.insert(name.to_string(), read_tree(&tree));
        let artifact = builder.component(name, &platform, &tree).unwrap();
        let mut component = template.clone();
        component.platforms = [(platform.clone(), artifact)].into();
        if *name != "agent" {
            component.install = crate::document::Install::Manual;
        }
        document.components.insert(name.to_string(), component);
    }
    edit(&mut document);
    builder
        .finish(&document, |data| builder::sign(&KEY, data))
        .unwrap();
    let layout = Layout::open(&temp.path().join("layout")).unwrap();
    let SignedDocument {
        document,
        signature,
    } = layout.signed_document(None).unwrap();
    Sample {
        release: verify(&document, signature).unwrap(),
        layout,
        trees: expected,
        _temp: temp,
    }
}

/// The active release and what was chosen of it.
type Active = Option<(ReleaseId, BTreeSet<String>)>;

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn amd64() -> [Platform; 1] {
    ["linux/amd64".to_string().try_into().unwrap()]
}

impl Sample {
    fn select(&self, names: &[&str]) -> Selection {
        self.release.select(&set(names), &amd64()).unwrap()
    }

    fn active(&self, names: &[&str]) -> Active {
        Some((self.id(names), set(names)))
    }

    fn id(&self, names: &[&str]) -> ReleaseId {
        ReleaseId::new(&self.release, &self.select(names))
    }

    fn install(&self, store: &mut Store, names: &[&str]) -> Result<ReleaseId> {
        store.install(&self.release, &self.select(names), &self.layout)
    }

    fn update(&self, store: &mut Store, names: &[&str], wanted: Wanted) -> Result<()> {
        let id = self.install(store, names)?;
        store.activate(&id, &set(names), wanted)
    }
}

const PLUGINS: &[(&str, &str)] = &[
    ("usr/libexec/plugins.d/go.d.plugin", "go"),
    ("usr/lib/go.d.conf", "-> conf.d/go.d.conf"),
    ("usr/lib/conf.d/go.d.conf", "conf"),
];

/// Three versions. The second shares the plugins with the first; the third cannot return to the first.
static SAMPLES: LazyLock<[Sample; 3]> = LazyLock::new(|| {
    let agent = |version| {
        [
            ("usr/sbin/netdata", version),
            ("usr/libexec/plugins.d/apps.plugin", "apps"),
        ]
    };
    [
        sample(
            "v2.12.0",
            "v2.10.0",
            &[("agent", &agent("one")), ("plugins", PLUGINS)],
        ),
        sample(
            "v2.13.0",
            "v2.11.0",
            &[("agent", &agent("two")), ("plugins", PLUGINS)],
        ),
        sample(
            "v2.14.0",
            "v2.13.0",
            &[("agent", &agent("three")), ("plugins", PLUGINS)],
        ),
    ]
});

fn samples() -> impl Iterator<Item = &'static Sample> {
    SAMPLES.iter().chain(&*changes::HISTORY)
}

fn open(path: &Path) -> Store {
    Store::open(path, manager()).unwrap()
}

fn names(dir: &Path) -> BTreeSet<String> {
    let entries = fs::read_dir(dir).unwrap();
    entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

/// What the archive with this digest holds.
fn files_of(digest: &Digest) -> &'static Files {
    let found = samples().find_map(|sample| {
        let components = &sample.release.document().components;
        let name = components
            .iter()
            .find(|(_, c)| c.platforms.values().any(|a| a.digest == *digest));
        name.map(|(name, _)| &sample.trees[name])
    });
    found.expect("an archive of a sample")
}

/// Checks every invariant of the module documentation that a look at the disk can, after these releases were active.
fn assert_invariants(path: &Path, activated: &[&Sample]) {
    assert_archives(path);
    assert_releases(path, activated);
}

fn assert_archives(path: &Path) {
    let store = open(path);
    for name in names(&path.join(COMPONENTS)) {
        let digest = Digest::from_hex(&name).unwrap();
        let found = read_tree(&path.join(COMPONENTS).join(&name).join(TREE));
        assert_eq!(&found, files_of(&digest));
        assert!(store.is_reusable(&digest));
    }
    for digest in store.archives_of(&store.releases().unwrap()).unwrap() {
        assert!(store.components.kind(digest.hex()).unwrap().is_some());
    }
}

fn assert_releases(path: &Path, activated: &[&Sample]) {
    let store = open(path);
    let state = store.read_state().unwrap().unwrap();
    let active = store.active().unwrap();
    let mut expected: BTreeSet<_> = [LOCK, RELEASES, COMPONENTS, STAGING, STATE]
        .map(String::from)
        .into();
    expected.extend(active.is_some().then(|| CURRENT.to_owned()));
    assert_eq!(names(path), expected);
    assert!(names(&path.join(STAGING)).is_empty());

    for id in store.releases().unwrap() {
        let release = load(&store.root, &id, manager()).unwrap();
        let files = release.components.values().map(files_of);
        let expected: Files = files
            .flatten()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(read_tree(&release.tree), expected);
        assert_eq!(store.verify(&id).unwrap(), []);
        let file = |name| fs::read(path.join(RELEASES).join(id.as_str()).join(name)).unwrap();
        let sample = samples().find(|s| s.release.document().version == id.version());
        let signed = &sample.unwrap().release.signed;
        assert!(file(DOCUMENT) == signed.document && file(SIGNATURE) == signed.signature);
    }

    assert_eq!(state.pending, None);
    let now = state.now;
    let floors = activated
        .iter()
        .map(|s| s.release.document().oldest_rollback);
    assert_eq!(now.floor, floors.max());
    if let Some(active) = &active {
        assert!(now.floor <= Some(active.build.version));
        assert!(now.floor >= Some(active.oldest_rollback));
    }
    let is_complete = |id: &ReleaseId, chosen: &BTreeSet<String>| {
        let document = store.document(id).unwrap();
        let names = complete(&document, chosen).unwrap().into_keys();
        names.eq(load(&store.root, id, manager()).unwrap().components.keys())
    };
    match &active {
        Some(active) => assert!(is_complete(&active.id, &now.chosen), "{:?}", now.chosen),
        None => assert!(now.chosen.is_empty()),
    }
    if let Some(Previous { release, chosen }) = now.previous {
        assert!(is_complete(&release, &chosen), "{chosen:?}");
        assert!(active.is_some_and(|a| a.id != release));
    }
}

fn active(path: &Path) -> Option<ReleaseId> {
    Store::read_active(path, manager()).unwrap().map(|r| r.id)
}

fn active_in(store: &Store) -> Active {
    let id = store.active().unwrap()?.id;
    let chosen = store.chosen(&id).unwrap();
    Some((id, chosen))
}

#[test]
fn a_release_is_installed_updated_and_rolled_back() {
    let [one, two, three] = &*SAMPLES;
    let temp = tempdir();
    let path = temp.path().join("store");
    let mut store = open(&path);
    assert!(store.active().unwrap().is_none());
    assert!(store.rollback_target().unwrap().is_none());

    one.update(&mut store, &["plugins"], UPDATE).unwrap();
    let release = store.active().unwrap().unwrap();
    assert_eq!(release.id, one.id(&["plugins"]));
    assert_eq!(
        fs::read_to_string(path.join("current/usr/sbin/netdata")).unwrap(),
        "one"
    );
    assert_eq!(
        fs::read_to_string(release.tree.join("usr/lib/go.d.conf")).unwrap(),
        "conf"
    );
    assert!(store.rollback_target().unwrap().is_none());

    two.update(&mut store, &["plugins"], UPDATE).unwrap();
    // The release before still runs, from files of its own version.
    assert_eq!(
        fs::read_to_string(release.tree.join("usr/sbin/netdata")).unwrap(),
        "one"
    );
    assert_eq!(
        fs::read_to_string(path.join("current/usr/sbin/netdata")).unwrap(),
        "two"
    );
    assert_eq!(
        store.rollback_target().unwrap().unwrap().id,
        one.id(&["plugins"])
    );

    // The plugins are the same files.
    let inode = |sample: &Sample| {
        let id = sample.id(&["plugins"]);
        path.join(target(&id))
            .join(PLUGINS[0].0)
            .metadata()
            .unwrap()
            .ino()
    };
    assert_eq!(inode(one), inode(two));

    // Back, which needs a request, and forward again, which does not.
    let back = one.id(&["plugins"]);
    assert!(matches!(
        store.activate(&back, &set(&["plugins"]), UPDATE),
        Err(StoreError::Refused(Refused::Older { .. }))
    ));
    store
        .activate(&back, &set(&["plugins"]), back_to(one))
        .unwrap();
    assert_eq!(active(&path), Some(back));
    assert!(
        store.rollback_target().unwrap().is_none(),
        "the previous one is newer"
    );
    store
        .activate(&two.id(&["plugins"]), &set(&["plugins"]), UPDATE)
        .unwrap();

    three.update(&mut store, &["plugins"], UPDATE).unwrap();
    drop(store);
    assert_invariants(&path, &[one, two, three]);
}

#[test]
fn the_floor_survives_a_rollback() {
    let [one, two, three] = &*SAMPLES;
    let temp = tempdir();
    let mut store = open(temp.path());
    for sample in [one, two, three] {
        sample.update(&mut store, &[], UPDATE).unwrap();
    }
    store
        .activate(&two.id(&[]), &set(&[]), back_to(two))
        .unwrap();
    // The second version could return to the first, but the third has changed the data since.
    let floor = "v2.13.0".parse().unwrap();
    for wanted in [UPDATE, back_to(one)] {
        match store.activate(&one.id(&[]), &set(&[]), wanted) {
            Err(StoreError::Refused(Refused::BelowFloor { floor: found, .. })) => {
                assert_eq!(found, floor);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            store.check(&one.release, wanted),
            Err(StoreError::Refused(Refused::BelowFloor { .. }))
        ));
    }
    assert_eq!(store.active().unwrap().unwrap().id, two.id(&[]));
    drop(store);
    assert_invariants(temp.path(), &[one, two, three]);
}

#[test]
fn a_change_of_components_keeps_the_rollback_target() {
    let [one, two, _] = &*SAMPLES;
    let temp = tempdir();
    let mut store = open(temp.path());
    one.update(&mut store, &[], UPDATE).unwrap();
    two.update(&mut store, &[], UPDATE).unwrap();
    two.update(&mut store, &["plugins"], UPDATE).unwrap();
    assert_eq!(store.active().unwrap().unwrap().components.len(), 2);
    assert_eq!(store.rollback_target().unwrap().unwrap().id, one.id(&[]));
    // Whoever asked for the first one must not be told that all is well.
    for result in [
        store.check(&two.release, back_to(one)),
        store.activate(&two.id(&[]), &set(&[]), back_to(one)),
    ] {
        assert!(matches!(
            result,
            Err(StoreError::Refused(Refused::OtherVersion { .. }))
        ));
    }
    // And without a request, although the system follows another channel now.
    let nightly = Wanted {
        channel: Channel::Nightly,
        rollback: None,
    };
    store.activate(&two.id(&[]), &set(&[]), nightly).unwrap();
    assert!(matches!(
        store.check(&one.release, nightly),
        Err(StoreError::Refused(Refused::OtherChannel { .. }))
    ));
}

#[test]
fn pruning_keeps_what_is_needed() {
    let [one, two, three] = &*SAMPLES;
    let temp = tempdir();
    let mut store = open(temp.path());
    one.update(&mut store, &["plugins"], UPDATE).unwrap();
    two.update(&mut store, &[], UPDATE).unwrap();
    three.update(&mut store, &[], UPDATE).unwrap();
    let in_use = one.id(&["plugins"]);
    store.prune(std::slice::from_ref(&in_use)).unwrap();
    assert_eq!(store.releases().unwrap().len(), 3);

    store.prune(&[]).unwrap();
    assert_eq!(
        store.releases().unwrap(),
        [two.id(&[]), three.id(&[])].into()
    );
    // Of the four archives, those of the first agent and of the plugins are gone.
    assert_eq!(store.components.entries().unwrap().len(), 2);
    assert!(matches!(
        store.activate(&in_use, &set(&["plugins"]), back_to(one)),
        Err(StoreError::NotInstalled(id)) if id == in_use
    ));
    drop(store);
    assert_invariants(temp.path(), &[one, two, three]);
}

/// Stops the store before each change it makes to the disk, and again during the recovery from that.
fn crash_everywhere(
    prepare: impl Fn(&mut Store),
    change: impl Fn(&mut Store) -> Result<()>,
    (before, activated_before): (Active, &[&Sample]),
    (after, activated): (Active, &[&Sample]),
) -> usize {
    let mut switched = false;
    for step in 0.. {
        for step_of_recovery in 0.. {
            let temp = tempdir();
            let path = temp.path();
            prepare(&mut open(path));
            match inject(step, Mode::Crash, || change(&mut open(path))) {
                Outcome::Finished(result) => {
                    result.unwrap();
                    assert_eq!(active_in(&open(path)), after);
                    assert_invariants(path, activated);
                    return step;
                }
                Outcome::Crashed => {}
                Outcome::Failed(_) => unreachable!(),
            }
            // The Agent can always be started, even before the recovery.
            let started = active(path);

            let recovery = inject(step_of_recovery, Mode::Crash, || {
                Store::open(path, manager()).map(drop)
            });
            let found = active_in(&open(path));
            assert_eq!(
                found.as_ref().map(|(id, _)| id),
                started.as_ref(),
                "recovery does not change the active release"
            );
            assert!(found == before || found == after, "step {step}: {found:?}");
            assert!(!switched || found == after, "step {step} went back");
            switched = found == after && before != after;
            let so_far = if found == after {
                activated
            } else {
                activated_before
            };
            assert_invariants(path, so_far);
            change(&mut open(path)).unwrap();
            assert_eq!(active_in(&open(path)), after);
            assert_invariants(path, activated);
            if matches!(recovery, Outcome::Finished(_)) {
                break;
            }
        }
    }
    unreachable!()
}

#[test]
fn a_crash_during_the_first_installation() {
    let one = &SAMPLES[0];
    let steps = crash_everywhere(
        |_| {},
        |store| one.update(store, &["plugins"], UPDATE),
        (None, &[]),
        (one.active(&["plugins"]), &[one]),
    );
    assert!(steps > 50, "{steps}");
}

#[test]
fn a_crash_during_an_update() {
    let [one, two, _] = &*SAMPLES;
    let steps = crash_everywhere(
        |store| one.update(store, &["plugins"], UPDATE).unwrap(),
        |store| two.update(store, &["plugins"], UPDATE),
        (one.active(&["plugins"]), &[one]),
        (two.active(&["plugins"]), &[one, two]),
    );
    assert!(steps > 30, "{steps}");
}

#[test]
fn a_crash_during_a_rollback() {
    let [_, two, three] = &*SAMPLES;
    crash_everywhere(
        |store| {
            two.update(store, &[], UPDATE).unwrap();
            three.update(store, &[], UPDATE).unwrap();
        },
        |store| store.activate(&two.id(&[]), &set(&[]), back_to(two)),
        (three.active(&[]), &[two, three]),
        (two.active(&[]), &[two, three]),
    );
}

#[test]
fn a_crash_during_the_removal_of_old_releases() {
    let [one, two, three] = &*SAMPLES;
    let steps = crash_everywhere(
        |store| {
            one.update(store, &["plugins"], UPDATE).unwrap();
            two.update(store, &[], UPDATE).unwrap();
            three.update(store, &[], UPDATE).unwrap();
        },
        |store| store.prune(&[]),
        (three.active(&[]), &[one, two, three]),
        (three.active(&[]), &[one, two, three]),
    );
    assert!(steps > 10, "{steps}");
}

#[test]
fn a_crash_while_the_store_is_created() {
    crash_everywhere(|_| {}, |_| Ok(()), (None, &[]), (None, &[]));
    for step in 0.. {
        let temp = tempdir();
        let path = temp.path().join("store");
        match inject(step, Mode::Crash, || {
            Store::open(&path, manager()).map(drop)
        }) {
            Outcome::Finished(result) => return result.unwrap(),
            _ => assert_invariants(&path, &[]),
        }
        // Nobody could use the directories otherwise.
        let mode = path.join(RELEASES).metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "step {step}");
    }
}

/// Fails each change in turn, as a full or broken disk would. The process goes on with the same store.
#[test]
fn errors_leave_the_store_as_a_crash_would() {
    let [one, two, _] = &*SAMPLES;
    let ids = [one, two].map(|s| s.id(&["plugins"]));
    for errno in [Errno::NOSPC, Errno::IO] {
        for step in 0.. {
            let temp = tempdir();
            let path = temp.path();
            let mut store = open(path);
            one.update(&mut store, &["plugins"], UPDATE).unwrap();
            match inject(step, Mode::Error(errno), || {
                two.update(&mut store, &["plugins"], UPDATE)
            }) {
                Outcome::Finished(result) => {
                    result.unwrap();
                    assert!(step > 30, "{step}");
                    break;
                }
                Outcome::Failed(Err(error)) => {
                    let text = error.to_string();
                    let reason = io::Error::from(errno).to_string();
                    assert!(text.contains(&reason), "step {step}: {text}");
                }
                // After the switch.
                Outcome::Failed(Ok(())) => assert_eq!(active(path).as_ref(), Some(&ids[1])),
                Outcome::Crashed => unreachable!(),
            }
            let found = store.active().unwrap().unwrap().id;
            assert!(ids.contains(&found), "step {step}");
            two.update(&mut store, &["plugins"], UPDATE).unwrap();
            assert_eq!(active(path).as_ref(), Some(&ids[1]));
            drop(store);
            assert_invariants(path, &[one, two]);
        }
    }
}

#[test]
fn a_failed_installation_leaves_nothing_behind() {
    let good = &SAMPLES[0];
    let temp = tempdir();
    let mut store = open(temp.path());
    // Damage the archive in a copy of the layout.
    let copy = tempdir();
    let builder = Builder::new(copy.path()).unwrap();
    drop(builder);
    fs::write(copy.path().join("index.json"), "{}").unwrap();
    let agent = &good.select(&[]).components()["agent"].clone();
    let blob = copy.path().join("blobs/sha256").join(agent.digest.hex());
    let layout = Layout::open(copy.path()).unwrap();
    let install = |store: &mut Store| store.install(&good.release, &good.select(&[]), &layout);

    match install(&mut store) {
        Err(StoreError::Layout {
            component,
            source: LayoutError::Missing { .. },
        }) => {
            assert_eq!(component, "agent");
        }
        other => panic!("{other:?}"),
    }
    let mut data = Vec::new();
    io::copy(&mut good.layout.blob(&agent.digest).unwrap(), &mut data).unwrap();
    data[40] ^= 1;
    fs::write(&blob, &data).unwrap();
    match install(&mut store) {
        Err(StoreError::Unpack {
            component,
            source: UnpackError::Digest { expected, .. },
        }) => {
            assert_eq!((component.as_str(), expected), ("agent", agent.digest));
        }
        other => panic!("{other:?}"),
    }
    for dir in [STAGING, COMPONENTS, RELEASES] {
        assert_eq!(
            fs::read_dir(temp.path().join(dir)).unwrap().count(),
            0,
            "{dir}"
        );
    }
}

#[test]
fn components_do_not_overwrite_each_other() {
    for (one, two, conflict) in [
        (("dir/file", "a"), ("dir/file", "b"), "dir/file"),
        (("dir/file", "a"), ("dir", "-> other"), "dir"),
        (("dir", "-> other"), ("dir/file", "a"), "dir"),
        (("dir", "a"), ("dir/file", "b"), "dir"),
    ] {
        let sample = sample(
            "v2.12.0",
            "v2.10.0",
            &[("agent", &[one]), ("plugins", &[two])],
        );
        let temp = tempdir();
        let mut store = open(temp.path());
        match sample.install(&mut store, &["plugins"]) {
            Err(StoreError::Conflict { component, path }) => {
                assert_eq!(
                    (component.as_str(), path.to_str()),
                    ("plugins", Some(conflict))
                );
            }
            other => panic!("{other:?}"),
        }
        sample.update(&mut store, &[], UPDATE).unwrap();
    }
}

#[test]
fn a_selection_belongs_to_its_release() {
    let [one, two, _] = &*SAMPLES;
    let temp = tempdir();
    let result = open(temp.path()).install(&one.release, &two.select(&[]), &two.layout);
    assert!(matches!(result, Err(StoreError::OtherRelease)));
}

#[test]
fn one_process_at_a_time() {
    let temp = tempdir();
    let store = open(temp.path());
    assert!(matches!(
        Store::open(temp.path(), manager()),
        Err(StoreError::Locked)
    ));
    // Starting the Agent does not wait for an update.
    assert_eq!(active(temp.path()), None);
    let mode = temp
        .path()
        .join(LOCK)
        .metadata()
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    drop(store);
    open(temp.path());
}

#[test]
fn a_directory_that_others_can_write_is_refused() {
    let temp = tempdir();
    for mode in [0o775, 0o757, 0o1777] {
        fs::set_permissions(temp.path(), PermissionsExt::from_mode(mode)).unwrap();
        for result in [
            Store::open(temp.path(), manager()).map(drop),
            Store::read_active(temp.path(), manager()).map(drop),
        ] {
            assert!(matches!(result, Err(StoreError::NotPrivate(_))), "{mode:o}");
        }
    }
}

#[test]
fn space_is_checked_before_anything_is_written() {
    let artifact = |unpacked_size, entries| Artifact {
        digest: Digest::of(b""),
        size: 1,
        unpacked_size,
        entries,
    };
    let (new, old) = (artifact(1 << 30, 1000), artifact(1 << 20, 10));
    let needed = space_for([&new].into_iter(), [&new, &old].into_iter());
    assert_eq!(
        needed,
        Space {
            bytes: RESERVE.bytes + (1 << 30) + 1000 * 4096 + 1010 * 4096,
            files: RESERVE.files + 1000,
        }
    );
    let check = |bytes, files| has_space(Path::new("/x"), needed, Space { bytes, files });
    check(needed.bytes, needed.files).unwrap();
    match check(needed.bytes - 1, needed.files) {
        Err(StoreError::NoSpace {
            needed: n, free, ..
        }) => {
            assert_eq!((n, free), (needed.bytes, needed.bytes - 1));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        check(needed.bytes, needed.files - 1),
        Err(StoreError::NoInodes { .. })
    ));
}

mod changes;
mod damage;
mod power;
