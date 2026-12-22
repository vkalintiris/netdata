// SPDX-License-Identifier: GPL-3.0-or-later

//! What only root can show: who owns the files of a release, and what an unprivileged user can do to root's work.
//!
//! Runs in a container, see run-privileged.sh, which provides the small file systems.

use nd_release::builder::{Builder, sign, steps};
use nd_release::document::{Artifact, Component, Document, FORMAT, Install, TYPE};
use nd_release::*;
use pgp::composed::{KeyType, SecretKeyParamsBuilder, SignedSecretKey};
use pgp::types::KeyDetails;
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime};

const NOBODY: u32 = 65534;

struct Context {
    key: SignedSecretKey,
    keys: KeyRing,
    manager: Version,
    platform: Platform,
}

impl Context {
    fn new() -> Self {
        let key = SecretKeyParamsBuilder::default()
            .key_type(KeyType::Rsa(2048))
            .can_sign(true)
            .primary_user_id("Test <test@example.com>".into())
            .build()
            .unwrap()
            .generate(&mut rand::rng())
            .unwrap();
        let public = key.to_public_key();
        let fingerprint = public.primary_key.fingerprint().to_string();
        let armored = public.to_armored_string(Default::default()).unwrap();
        Context {
            keys: KeyRing::new(&[(&fingerprint, &armored)]).unwrap(),
            key,
            manager: "v2.14.0".parse().unwrap(),
            platform: Platform::of_this_system().remove(0),
        }
    }

    /// A signed release in a layout, whose agent has this archive, or a small tree.
    fn layout(&self, path: &Path, archive: Option<&[u8]>, resize: impl FnOnce(&mut Artifact)) {
        self.build(path, 0, archive, resize);
    }

    /// Later builds of the same version are newer releases, with their own files.
    fn build(
        &self,
        path: &Path,
        number: u64,
        archive: Option<&[u8]>,
        resize: impl FnOnce(&mut Artifact),
    ) {
        let mut builder = Builder::new(path).unwrap();
        let mut artifact = match archive {
            Some(archive) => builder
                .archive("agent", &self.platform, archive, 1 << 20, 100)
                .unwrap(),
            None => {
                let tree = path.with_extension("tree");
                fs::create_dir_all(tree.join("usr/bin")).unwrap();
                let program = tree.join("usr/bin/program");
                fs::write(&program, "#!/bin/sh\necho works\n").unwrap();
                fs::set_permissions(&program, PermissionsExt::from_mode(0o775)).unwrap();
                fs::write(tree.join("usr/data"), format!("data {number}")).unwrap();
                symlink("usr/bin", tree.join("bin")).unwrap();
                chown(&program, Some(NOBODY), Some(NOBODY)).unwrap();
                builder.component("agent", &self.platform, &tree).unwrap()
            }
        };
        resize(&mut artifact);
        let version: Version = "v2.14.0".parse().unwrap();
        let agent = Component {
            description: "the agent".into(),
            install: Install::Required,
            requires: BTreeSet::new(),
            replaces: BTreeSet::new(),
            platforms: [(self.platform.clone(), artifact)].into(),
        };
        let document = Document {
            r#type: TYPE.into(),
            format: FORMAT,
            version,
            channel: Channel::Stable,
            created: 1_798_000_000 + number,
            oldest_rollback: version,
            minimum_manager: version,
            components: [("agent".to_owned(), agent)].into(),
            retired: Default::default(),
            policy: serde_json::value::RawValue::from_string("{}".into()).unwrap(),
            annotations: Default::default(),
        };
        builder
            .finish(&document, |data| sign(&self.key, data))
            .unwrap();
    }

    fn install(&self, layout: &Path, store: &Path) -> Result<PathBuf, StoreError> {
        let layout = Layout::open(layout).unwrap();
        let signed = layout.signed_document(None).unwrap();
        let release = Release::verify(signed, &self.keys, self.manager, SystemTime::now()).unwrap();
        let platforms = std::slice::from_ref(&self.platform);
        let selection = release.select(&BTreeSet::new(), platforms).unwrap();
        let mut store = Store::open(store, self.manager)?;
        let id = store.install(&release, &selection, &layout)?;
        store.activate(
            &id,
            &BTreeSet::new(),
            Wanted {
                channel: Channel::Stable,
                rollback: None,
            },
        )?;
        Ok(store.active()?.unwrap().tree)
    }
}

fn walk(path: &Path, visit: &mut impl FnMut(&Path, &fs::Metadata)) {
    let meta = path.symlink_metadata().unwrap();
    visit(path, &meta);
    if meta.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            walk(&entry.unwrap().path(), visit);
        }
    }
}

fn assert_owned_by_root(store: &Path) {
    walk(store, &mut |path, meta| {
        assert_eq!((meta.uid(), meta.gid()), (0, 0), "{path:?}");
        let expected = match path.strip_prefix(store).unwrap().to_str().unwrap() {
            "staging" => 0o700,
            "lock" => 0o600,
            _ if meta.is_symlink() => 0o777,
            name if meta.is_dir() || name.ends_with("program") => 0o755,
            _ => 0o644,
        };
        assert_eq!(meta.mode() & 0o7777, expected, "{path:?}");
        assert_eq!(attributes(path), 0, "{path:?}");
    });
}

/// The size of the list of extended attributes, where file capabilities and access lists are.
fn attributes(path: &Path) -> usize {
    rustix::fs::llistxattr(
        CString::new(path.to_str().unwrap()).unwrap().as_c_str(),
        &mut [0u8; 0][..],
    )
    .unwrap()
}

fn files_belong_to_root(context: &Context, temp: &Path) {
    context.layout(&temp.join("layout"), None, |_| {});
    // Whoever creates files here gives them this group, and the umask takes nothing away.
    let parent = temp.join("shared");
    fs::create_dir(&parent).unwrap();
    chown(&parent, None, Some(NOBODY)).unwrap();
    fs::set_permissions(&parent, PermissionsExt::from_mode(0o2755)).unwrap();
    let store = parent.join("store");
    let umask = rustix::process::umask(rustix::fs::Mode::empty());
    let tree = context.install(&temp.join("layout"), &store).unwrap();
    rustix::process::umask(umask);
    assert_owned_by_root(&store);

    let output = Command::new(tree.join("bin/program"))
        .uid(NOBODY)
        .gid(NOBODY)
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"works\n");

    // Whoever owns a program that root starts is root.
    let opened = Store::open(&store, context.manager).unwrap();
    let id = opened.active().unwrap().unwrap().id;
    assert_eq!(opened.verify(&id).unwrap(), []);
    chown(tree.join("usr/bin/program"), Some(NOBODY), None).unwrap();
    chown(tree.join("usr"), None, Some(NOBODY)).unwrap();
    assert_eq!(
        opened.verify(&id).unwrap(),
        ["usr", "usr/bin/program"].map(|path| FileChange::Changed(path.into()))
    );
}

/// The archive names other owners. It could not be changed like this without the signing key.
fn owners_in_an_archive_are_ignored(context: &Context, temp: &Path) {
    let mut archive = tar::Builder::new(zstd::Encoder::new(Vec::new(), 1).unwrap());
    for (name, kind) in [
        ("usr", tar::EntryType::Directory),
        ("usr/file", tar::EntryType::Regular),
    ] {
        let mut header = tar::Header::new_ustar();
        header.set_path(name).unwrap();
        header.set_entry_type(kind);
        header.set_mode(if kind.is_dir() { 0o755 } else { 0o644 });
        header.set_uid(NOBODY.into());
        header.set_gid(NOBODY.into());
        header.set_username("nobody").unwrap();
        header.set_size(0);
        header.set_cksum();
        archive.append(&header, std::io::empty()).unwrap();
    }
    let archive = archive.into_inner().unwrap().finish().unwrap();
    context.layout(&temp.join("layout"), Some(&archive), |_| {});
    context
        .install(&temp.join("layout"), &temp.join("store"))
        .unwrap();
    assert_owned_by_root(&temp.join("store"));
}

/// The staging area belongs to the unprivileged downloader, which may have been taken over.
fn root_is_not_led_astray(context: &Context, temp: &Path) {
    let layout = temp.join("layout");
    context.layout(&layout, None, |_| {});
    walk(&layout, &mut |path, _| {
        chown(path, Some(NOBODY), Some(NOBODY)).unwrap()
    });
    let document = Layout::open(&layout)
        .unwrap()
        .signed_document(None)
        .unwrap();
    let document: serde_json::Value = serde_json::from_slice(&document.document).unwrap();
    let platforms = document["components"]["agent"]["platforms"]
        .as_object()
        .unwrap();
    let digest = platforms.values().next().unwrap()["digest"]
        .as_str()
        .unwrap();
    let blob = layout.join("blobs").join(digest.replace(':', "/"));

    let refused = |what: &str| match context.install(&layout, &temp.join("store")) {
        Err(StoreError::Layout {
            source: LayoutError::Io(e),
            ..
        }) => assert_eq!(e.source.raw_os_error(), Some(22), "{what}"),
        other => panic!("{what}: {other:?}"),
    };
    fs::remove_file(&blob).unwrap();
    symlink("/etc/shadow", &blob).unwrap();
    refused("link");
    fs::remove_file(&blob).unwrap();
    let fifo = CString::new(blob.to_str().unwrap()).unwrap();
    let mode = rustix::fs::Mode::from_raw_mode(0o666);
    rustix::fs::mknodat(rustix::fs::CWD, &*fifo, rustix::fs::FileType::Fifo, mode, 0).unwrap();
    let start = Instant::now();
    refused("FIFO");
    assert!(start.elapsed().as_secs() < 5);
}

fn a_store_of_someone_else_is_refused(context: &Context, temp: &Path) {
    let store = temp.join("store");
    fs::create_dir(&store).unwrap();
    chown(&store, Some(NOBODY), None).unwrap();
    assert!(matches!(
        Store::open(&store, context.manager),
        Err(StoreError::NotPrivate(path)) if path == store
    ));
}

/// The second file system is large enough but allows few files.
fn a_small_disk_is_noticed(context: &Context, temp: &Path) {
    let layout = temp.join("layout");
    context.layout(&layout, None, |artifact| artifact.unpacked_size = 40 << 20);
    match context.install(&layout, Path::new("/small/store")) {
        Err(StoreError::NoSpace { needed, free, .. }) => {
            assert!(needed > 104 << 20 && free <= 100 << 20, "{needed} {free}");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        context.install(&layout, Path::new("/few/store")),
        Err(StoreError::NoInodes { free, .. }) if free < 200
    ));
}

/// A process died during an activation, and then the disk was filled to the last byte.
fn a_full_disk_can_be_cleared(context: &Context, temp: &Path) {
    let store = Path::new("/small/full");
    for number in 0..3 {
        let layout = temp.join(format!("layout-{number}"));
        context.build(&layout, number, None, |_| {});
        context.install(&layout, store).unwrap();
    }
    let record = store.join("state.json");
    let mut state: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    let id = Store::read_active(store, context.manager)
        .unwrap()
        .unwrap()
        .id;
    state["pending"] = serde_json::json!({"release": id.as_str(), "then": state["now"]});
    fs::write(&record, state.to_string()).unwrap();

    let mut file = fs::File::create("/small/fill").unwrap();
    for size in [1 << 20, 4096, 1] {
        while file.write_all(&vec![1; size]).is_ok() {}
    }
    let new = fs::write("/small/new", "x").unwrap_err();
    assert_eq!(new.raw_os_error(), Some(28));
    fs::remove_file("/small/new").unwrap();

    let mut opened = Store::open(store, context.manager).unwrap();
    assert_eq!(opened.releases().unwrap().len(), 3);
    assert_eq!(fs::read_to_string(&record).unwrap(), state.to_string());
    opened.prune(&[]).unwrap();
    assert_eq!(opened.releases().unwrap().len(), 2);
    drop(opened);
    // There is space for the record again.
    drop(Store::open(store, context.manager).unwrap());
    assert!(
        fs::read_to_string(&record)
            .unwrap()
            .contains("\"pending\": null")
    );
    fs::remove_file("/small/fill").unwrap();
}

const IN_IMAGE: &str = "/image/store";

/// Installs three releases where the next container finds them in its image.
fn fill_image(context: &Context) {
    for number in 0..3 {
        let layout = PathBuf::from(format!("/image/layout-{number}"));
        fs::create_dir_all("/image").unwrap();
        context.build(&layout, number, None, |_| {});
        context.install(&layout, Path::new(IN_IMAGE)).unwrap();
    }
}

fn a_release_in_the_image_cannot_be_removed(context: &Context, _: &Path) {
    let path = Path::new(IN_IMAGE);
    let before = Store::read_active(path, context.manager).unwrap().unwrap();
    let mut store = Store::open(path, context.manager).unwrap();
    match store.prune(&[]) {
        Err(e @ StoreError::NotOnVolume(_)) => {
            let text = e.to_string();
            assert!(text.starts_with("/image/store/releases/v2.14.0-"), "{text}");
            assert!(
                text.contains("keep the whole installation on a volume"),
                "{text}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(store.releases().unwrap().len(), 3);
    for id in store.releases().unwrap() {
        assert_eq!(store.verify(&id).unwrap(), []);
    }
    assert_eq!(store.active().unwrap().unwrap().id, before.id);
    drop(store);
    // Updates work, only the space is not freed.
    context.build(Path::new("/work/layout"), 3, None, |_| {});
    context.install(Path::new("/work/layout"), path).unwrap();
    let after = Store::read_active(path, context.manager).unwrap().unwrap();
    assert_ne!(after.id, before.id);
}

type Test = fn(&Context, &Path);

/// The static build runs as root, and so does its check that the Agent runs.
fn what_a_build_as_root_leaves_is_refused(_: &Context, temp: &Path) {
    let tree = temp.join("tree");
    fs::create_dir(&tree).unwrap();
    let definition = temp.join("components.json");
    let text = r#"{
        "minimum_manager": "v2.14.0", "oldest_rollback": "v2.14.0",
        "platforms": { "linux/amd64": { "absent": [] } },
        "components": { "agent": { "description": "Agent", "install": "required",
            "files": ["capable", "foreign", "usr/lib/netdata/nd-manager/policy.json"] } }
    }"#;
    fs::write(&definition, text).unwrap();
    let policy = tree.join("usr/lib/netdata/nd-manager/policy.json");
    fs::create_dir_all(policy.parent().unwrap()).unwrap();
    fs::write(policy, r#"{ "programs": {} }"#).unwrap();
    let (capable, foreign) = (tree.join("capable"), tree.join("foreign"));
    fs::write(&capable, "").unwrap();
    fs::write(&foreign, "").unwrap();
    let archive = |out: &str| {
        let platform = "linux/amd64".to_owned().try_into().unwrap();
        let commit = "0".repeat(40);
        let version = ("v2.14.0".parse().unwrap(), &commit[..]);
        let out = temp.join(out);
        steps::archive(&tree, &platform, version, &definition, 1, 1, &out)
    };
    archive("plain").unwrap();

    // Version 2, cap_net_raw=ep.
    let mut capability = [0; 20];
    capability[..8].copy_from_slice(&[1, 0, 0, 2, 0, 0x20, 0, 0]);
    let flags = rustix::fs::XattrFlags::empty();
    rustix::fs::setxattr(&capable, "security.capability", &capability, flags).unwrap();
    chown(&foreign, Some(NOBODY), None).unwrap();
    let error = archive("changed").unwrap_err().to_string();
    assert_eq!(error.lines().count(), 3, "{error}");
    assert!(error.contains("capable: file capabilities"), "{error}");
    assert!(
        error.contains("foreign: it belongs to uid 65534"),
        "{error}"
    );
    assert!(!temp.join("changed").exists());
}

const TESTS: [(&str, Test); 7] = [
    ("files_belong_to_root", files_belong_to_root),
    (
        "owners_in_an_archive_are_ignored",
        owners_in_an_archive_are_ignored,
    ),
    ("root_is_not_led_astray", root_is_not_led_astray),
    (
        "a_store_of_someone_else_is_refused",
        a_store_of_someone_else_is_refused,
    ),
    ("a_small_disk_is_noticed", a_small_disk_is_noticed),
    ("a_full_disk_can_be_cleared", a_full_disk_can_be_cleared),
    (
        "what_a_build_as_root_leaves_is_refused",
        what_a_build_as_root_leaves_is_refused,
    ),
];

fn main() {
    if !rustix::process::geteuid().is_root() {
        println!("privileged: not run, needs root; use nd-release/tests/run-privileged.sh");
        return;
    }
    let context = Context::new();
    let tests: &[(&str, Test)] = match std::env::args().nth(1).as_deref() {
        Some("fill-image") => return fill_image(&context),
        Some("use-image") => &[(
            "a_release_in_the_image_cannot_be_removed",
            a_release_in_the_image_cannot_be_removed,
        )],
        _ => &TESTS,
    };
    for (name, test) in tests {
        let temp = Path::new("/work").join(name);
        fs::create_dir_all(&temp).unwrap();
        test(&context, &temp);
        println!("ok {name}");
    }
}
