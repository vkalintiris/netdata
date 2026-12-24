// SPDX-License-Identifier: GPL-3.0-or-later

//! The program that builds releases, from trees to installed releases, with signatures that gpg made.
//!
//! `real_trees_make_releases` does the same with complete trees of the Agent, which nobody has in a checkout:
//!
//! ```sh
//! ND_RELEASE_TREES=/tree/of/v2.14.0:/tree/of/v2.14.1 cargo test --release -p nd-release --features builder \
//!   --test build_release -- --ignored --nocapture
//! ```

use nd_release::builder::Builder;
use nd_release::*;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime};
use tempfile::TempDir;

/// A key of gpg, which signs as the build system does.
struct Gpg {
    home: TempDir,
    fingerprint: String,
}

impl Gpg {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), PermissionsExt::from_mode(0o700)).unwrap();
        let mut gpg = Gpg {
            home,
            fingerprint: String::new(),
        };
        gpg.run(&[
            "--quick-generate-key",
            "Test <test@example.com>",
            "rsa3072",
            "sign",
            "never",
        ]);
        let list = gpg.run(&["--with-colons", "--fingerprint"]);
        let list = String::from_utf8(list).unwrap();
        let line = list.lines().find_map(|l| l.strip_prefix("fpr:")).unwrap();
        gpg.fingerprint = line.trim_matches(':').to_owned();
        let public = gpg.run(&["--armor", "--export"]);
        fs::write(gpg.public(), public).unwrap();
        gpg
    }

    fn public(&self) -> PathBuf {
        self.home.path().join("public.asc")
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command.env("GNUPGHOME", self.home.path());
        command
    }

    fn run(&self, args: &[&str]) -> Vec<u8> {
        let mut command = self.command("gpg");
        command.args([
            "--batch",
            "--quiet",
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
        ]);
        let output = command.args(args).output().expect("these tests need gpg");
        assert!(output.status.success(), "{output:?}");
        output.stdout
    }

    fn sign(&self, file: &Path) -> PathBuf {
        let mut signature = file.as_os_str().to_owned();
        signature.push(".sig");
        let _ = fs::remove_file(&signature);
        self.run(&["--detach-sign", file.to_str().unwrap()]);
        signature.into()
    }

    fn keys(&self) -> KeyRing {
        let public = fs::read_to_string(self.public()).unwrap();
        KeyRing::new(&[(&self.fingerprint, &public)]).unwrap()
    }
}

impl Drop for Gpg {
    fn drop(&mut self) {
        // It started an agent, which would stay.
        let mut stop = self.command("gpgconf");
        let _ = stop.args(["--kill", "all"]).stderr(Stdio::null()).status();
    }
}

fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nd-build-release"));
    command.args(args);
    command
}

fn run(command: &mut Command) {
    let output = command.output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{error}");
}

#[track_caller]
fn refused(command: &mut Command, reason: &str) {
    let output = command.output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(error.contains(reason), "{error}");
}

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn archive(definition: &Path, tree: &Path, platform: &str, version: &str, out: &Path) -> Command {
    let mut command = command(&["archive", "--platform", platform, "--version", version]);
    command.args(["--commit", COMMIT]);
    command.arg("--components").arg(definition);
    command.arg("--tree").arg(tree).arg("--out").arg(out);
    command
}

/// Of the list as it is now. What builds report is another matter: see `only_what_builds_reported_is_taken`.
fn digest(dir: &Path) -> String {
    Digest::of(&fs::read(dir.join("platform.json")).unwrap()).to_string()
}

/// Without what tells whether this is the first release.
fn combine_next(definition: &Path, created: u64, platforms: &[&Path], out: &Path) -> Command {
    let mut command = command(&["combine", "--created", &created.to_string()]);
    command.arg("--components").arg(definition);
    for dir in platforms {
        command.args(["--digest", &digest(dir)]);
    }
    command.arg("--out").arg(out).args(platforms);
    command
}

fn combine(definition: &Path, created: u64, platforms: &[&Path], out: &Path) -> Command {
    let mut command = combine_next(definition, created, platforms, out);
    command.arg("--first-release");
    command
}

/// With the digest of the document as it is now. What `combine` reported is another matter: see
/// `only_what_was_combined_is_finished`.
fn finish(
    gpg: &Gpg,
    document: &Path,
    signature: &Path,
    platforms: &[&Path],
    out: &Path,
) -> Command {
    let mut command = command(&["finish", "--fingerprint", &gpg.fingerprint]);
    command.arg("--public-key").arg(gpg.public());
    command
        .arg("--document")
        .arg(document)
        .arg("--signature")
        .arg(signature);
    let digest = Digest::of(&fs::read(document).unwrap()).to_string();
    command.args(["--document-digest", &digest]);
    command.arg("--out").arg(out).args(platforms);
    command
}

/// The contents of a tree, or of a layout: what a file is, whether it can be run, and its digest or target.
fn contents(root: &Path) -> BTreeMap<PathBuf, String> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            let text = if meta.is_dir() {
                pending.push(path.clone());
                "directory".into()
            } else if meta.is_symlink() {
                format!("link to {}", fs::read_link(&path).unwrap().display())
            } else {
                let program = meta.mode() & 0o100 != 0;
                format!("{program} {}", Digest::of(&fs::read(&path).unwrap()))
            };
            found.insert(path.strip_prefix(root).unwrap().to_owned(), text);
        }
    }
    found
}

fn write(tree: &Path, name: &str, data: impl AsRef<[u8]>, mode: u32) {
    let path = tree.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, data).unwrap();
    fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
}

const PLATFORMS: [&str; 2] = ["linux/amd64", "linux/arm/v6"];

/// A definition, and a tree for each platform and version.
struct Small {
    temp: TempDir,
    definition: PathBuf,
}

impl Small {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let definition = json!({
            "minimum_manager": "v2.14.0",
            "oldest_rollback": "v2.12.1",
            "platforms": {
                "linux/amd64": { "absent": [] },
                "linux/arm/v6": { "absent": ["usr/plugins/ebpf"] },
            },
            "components": {
                "agent": {
                    "description": "Agent",
                    "install": "required",
                    "files": ["usr/lib/netdata/nd-manager/policy.json", "usr/sbin/agent", "usr/sbin/link"],
                },
                "ebpf": {
                    "description": "eBPF",
                    "install": { "detected": [{ "path": "/sys/kernel/btf/vmlinux" }] },
                    "requires": ["data"],
                    "replaces": ["bpf"],
                    "files": ["usr/plugins/ebpf"],
                },
                "data": { "description": "Data", "install": "manual", "files": ["usr/data/"] },
            },
            "retired": { "perl": "Use 'data'." },
        });
        let small = Small {
            definition: temp.path().join("components.json"),
            temp,
        };
        fs::write(&small.definition, definition.to_string()).unwrap();
        small
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn tree(&self, name: &str, platform: &str) -> PathBuf {
        let tree = self.path(name);
        let policy = json!({
            "programs": {
                "agent": { "path": "usr/sbin/agent", "user": "netdata" },
                "ebpf": { "path": "usr/plugins/ebpf" },
                "xen": { "path": "usr/plugins/xen", "only_from_source": true },
            },
            "other": 1,
        });
        write(
            &tree,
            "usr/lib/netdata/nd-manager/policy.json",
            format!("{policy:#}\n"),
            0o644,
        );
        write(&tree, "usr/sbin/agent", format!("agent {name}"), 0o750);
        symlink("agent", tree.join("usr/sbin/link")).unwrap();
        write(
            &tree,
            "usr/data/a",
            format!("data {platform}").repeat(1000),
            0o600,
        );
        write(&tree, "usr/data/b/c", "the same", 0o674);
        if platform == "linux/amd64" {
            write(&tree, "usr/plugins/ebpf", "ebpf", 0o755);
        }
        tree
    }

    /// The names that are not there any more when a step has ended.
    #[track_caller]
    fn is_tidy(&self) {
        for entry in fs::read_dir(self.temp.path()).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(
                ![".new", ".check", ".layout"]
                    .iter()
                    .any(|end| name.ends_with(end)),
                "{name}"
            );
        }
    }

    /// The archives of all platforms, in directories that start with this name.
    fn archives(&self, name: &str, version: &str) -> [PathBuf; 2] {
        [0, 1].map(|i| {
            let tree = self.tree(&format!("{name}-tree{i}"), PLATFORMS[i]);
            let out = self.path(&format!("{name}-archives{i}"));
            run(&mut archive(
                &self.definition,
                &tree,
                PLATFORMS[i],
                version,
                &out,
            ));
            out
        })
    }
}

/// Builds a release of each of two versions, installs the first, updates to the second, and goes back.
fn journey(
    definition: &Path,
    temp: &Path,
    versions: [(&str, Vec<(&str, PathBuf)>); 2],
    partial: bool,
    options: &[&str],
) {
    let gpg = Gpg::new();
    let clock = |what: &str, since: Instant| println!("{what}: {:.1?}", since.elapsed());
    for (number, (version, trees)) in versions.iter().enumerate() {
        let mut platforms = Vec::new();
        for (platform, tree) in trees {
            let out = temp.join(format!("{version}-{}", platform.replace('/', "-")));
            let start = Instant::now();
            run(archive(definition, tree, platform, version, &out).args(options));
            clock("archive", start);
            platforms.push(out);
        }
        let platforms: Vec<&Path> = platforms.iter().map(PathBuf::as_path).collect();
        let document = temp.join(format!("{version}.json"));
        let created = 1_800_000_000 + number as u64;
        let mut step = combine_next(definition, created, &platforms, &document);
        if number == 0 {
            step.arg("--first-release");
        } else {
            let before = temp.join(format!("{}.json", versions[0].0));
            step.arg("--previous").arg(before);
            step.arg("--previous-components").arg(definition);
        }
        if partial {
            step.arg("--partial");
        }
        let start = Instant::now();
        run(&mut step);
        clock("combine", start);
        let signature = gpg.sign(&document);
        let (layout, file) = (temp.join(version), temp.join(format!("{version}.tar")));
        let start = Instant::now();
        let mut step = finish(&gpg, &document, &signature, &platforms, &layout);
        if partial {
            step.arg("--partial");
        }
        run(step.arg("--archive").arg(&file));
        clock("finish", start);
        println!("{version}: {} bytes", file.metadata().unwrap().len());
    }

    let keys = gpg.keys();
    let manager: Version = versions[0].0.parse().unwrap();
    let platform: Platform = versions[0].1[0].0.to_owned().try_into().unwrap();
    let path = temp.join("store");
    let mut store = Store::open(&path, manager).unwrap();
    let mut install = |source: &Path, rollback: Option<Version>| {
        let layout = Layout::open(source).unwrap();
        let signed = layout.signed_document(None).unwrap();
        let release = Release::verify(signed, &keys, manager, SystemTime::now()).unwrap();
        let components = release.document().components.iter();
        let chosen: BTreeSet<String> = components
            .filter(|(_, c)| c.platforms.contains_key(&platform))
            .map(|(name, _)| name.clone())
            .collect();
        let selection = release
            .select(&chosen, std::slice::from_ref(&platform))
            .unwrap();
        let wanted = Wanted {
            channel: Channel::Stable,
            rollback,
        };
        store.check(&release, wanted).unwrap();
        let id = store.install(&release, &selection, &layout).unwrap();
        store.activate(&id, &chosen, wanted).unwrap();
        assert!(store.verify(&id).unwrap().is_empty());
        let active = store.active().unwrap().unwrap();
        assert_eq!(active.id, id);
        (id, active.tree)
    };

    let start = Instant::now();
    let (first, tree) = install(&temp.join(versions[0].0), None);
    clock("install", start);
    assert_eq!(contents(&tree), contents(&versions[0].1[0].1));
    // From the file for systems without a network.
    let start = Instant::now();
    let (second, tree) = install(&temp.join(format!("{}.tar", versions[1].0)), None);
    clock("update", start);
    assert_eq!(contents(&tree), contents(&versions[1].1[0].1));
    assert_ne!(first, second);
    let start = Instant::now();
    let (back, tree) = install(&temp.join(versions[0].0), Some(manager));
    clock("rollback", start);
    assert_eq!(back, first);
    assert_eq!(contents(&tree), contents(&versions[0].1[0].1));
}

#[test]
fn a_release_is_built_installed_updated_and_rolled_back() {
    let small = Small::new();
    let trees = |name: &str| {
        let tree = |p: &&'static str| (*p, small.tree(&format!("{name}{}", p.len()), p));
        PLATFORMS.iter().map(tree).collect::<Vec<_>>()
    };
    let versions = [("v2.14.0", trees("one")), ("v2.14.1", trees("two"))];
    journey(&small.definition, small.temp.path(), versions, false, &[]);
    small.is_tidy();
}

#[test]
#[ignore = "needs two trees of the Agent"]
fn real_trees_make_releases() {
    let trees = std::env::var("ND_RELEASE_TREES").expect("ND_RELEASE_TREES is ONE:TWO");
    let (one, two) = trees.split_once(':').expect("ND_RELEASE_TREES is ONE:TWO");
    let definition =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packaging/oci/components.json");
    let temp = tempfile::tempdir().unwrap();
    let tree = |tree: &str| vec![("linux/amd64", PathBuf::from(tree))];
    let versions = [("v2.14.0", tree(one)), ("v2.14.1", tree(two))];
    journey(
        &definition,
        temp.path(),
        versions,
        true,
        &["--level", "9", "--jobs", "8"],
    );
}

#[test]
fn equal_input_gives_equal_bytes() {
    let small = Small::new();
    let gpg = Gpg::new();
    let tree = small.tree("tree", PLATFORMS[0]);
    let mut archives = Vec::new();
    for jobs in ["1", "3"] {
        let out = small.path(jobs);
        run(
            archive(&small.definition, &tree, PLATFORMS[0], "v2.14.0", &out).args(["--jobs", jobs]),
        );
        archives.push(out);
    }
    assert_eq!(contents(&archives[0]), contents(&archives[1]));

    let arm = small.path("arm");
    let tree = small.tree("arm-tree", PLATFORMS[1]);
    run(&mut archive(
        &small.definition,
        &tree,
        PLATFORMS[1],
        "v2.14.0",
        &arm,
    ));
    let one: [&Path; 2] = [&archives[0], &arm];
    let two: [&Path; 2] = [&arm, &archives[1]];
    let documents = [small.path("one.json"), small.path("two.json")];
    run(&mut combine(&small.definition, 1, &one, &documents[0]));
    run(&mut combine(&small.definition, 1, &two, &documents[1]));
    assert_eq!(
        fs::read(&documents[0]).unwrap(),
        fs::read(&documents[1]).unwrap()
    );

    let signature = gpg.sign(&documents[0]);
    let mut made = Vec::new();
    for (name, platforms) in [("one", one), ("two", two)] {
        let (layout, file) = (small.path(name), small.path(&format!("{name}.tar")));
        let mut step = finish(&gpg, &documents[0], &signature, &platforms, &layout);
        run(step.arg("--archive").arg(&file));
        made.push((contents(&layout), fs::read(file).unwrap()));
    }
    assert!(made[0] == made[1]);

    // Other programs also need the parts that nd-release does not read.
    let (layout, file) = &made[0];
    let mut packed = BTreeMap::new();
    for entry in tar::Archive::new(&file[..]).entries().unwrap() {
        let mut entry = entry.unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        let name = entry.path().unwrap().into_owned();
        packed.insert(name, format!("false {}", Digest::of(&data)));
    }
    let mut files = layout.clone();
    files.retain(|_, what| what != "directory");
    assert_eq!(packed, files);
}

#[test]
fn the_document_says_what_the_definition_says() {
    let small = Small::new();
    let [amd64, arm] = small.archives("a", "v2.13.0-3-nightly");
    let out = small.path("release.json");
    refused(
        &mut combine(&small.definition, 7, &[&amd64, &arm], &small.path("x")),
        "minimum_manager",
    );
    let definition = fs::read_to_string(&small.definition).unwrap();
    let definition = definition.replace("v2.14.0", "v2.13.0-1-nightly");
    fs::write(&small.definition, definition).unwrap();
    let [amd64, arm] = small.archives("b", "v2.13.0-3-nightly");
    run(&mut combine(&small.definition, 7, &[&amd64, &arm], &out));
    let text = fs::read_to_string(&out).unwrap();
    let document: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(document["version"], "v2.13.0-3-nightly");
    assert_eq!(document["channel"], "nightly");
    assert_eq!(document["created"], 7);
    assert_eq!(document["minimum_manager"], "v2.13.0-1-nightly");
    assert_eq!(document["oldest_rollback"], "v2.12.1");
    let definition = Digest::of(&fs::read(&small.definition).unwrap()).to_string();
    let annotations = json!({ "commit": COMMIT, "components": definition });
    assert_eq!(document["annotations"], annotations);
    let ebpf = &document["components"]["ebpf"];
    assert_eq!(ebpf["description"], "eBPF");
    assert_eq!(
        ebpf["install"],
        json!({ "detected": [{ "path": "/sys/kernel/btf/vmlinux" }] })
    );
    assert_eq!(ebpf["requires"], json!(["data"]));
    assert_eq!(ebpf["replaces"], json!(["bpf"]));
    assert_eq!(document["retired"], json!({ "perl": "Use 'data'." }));
    assert!(
        ebpf["platforms"]
            .as_object()
            .unwrap()
            .keys()
            .eq(["linux/amd64"])
    );
    assert_eq!(
        document["components"]["data"]["platforms"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    assert!(document["components"]["data"].get("replaces").is_none());
    // Byte for byte what the tree has.
    let policy = small.path("b-tree0/usr/lib/netdata/nd-manager/policy.json");
    assert!(text.contains(fs::read_to_string(policy).unwrap().trim()));
}

#[test]
fn a_bad_tree_leaves_nothing_behind() {
    let small = Small::new();
    let tree = small.tree("tree", PLATFORMS[0]);
    let out = small.path("out");
    let archive = |platform: &str| archive(&small.definition, &tree, platform, "v2.14.0", &out);
    refused(&mut archive("linux/riscv64"), "no platform linux/riscv64");
    refused(&mut archive(PLATFORMS[1]), "usr/plugins/ebpf: it is there");

    fs::set_permissions(
        tree.join("usr/plugins/ebpf"),
        PermissionsExt::from_mode(0o644),
    )
    .unwrap();
    write(&tree, "usr/plugins/new", "", 0o4755);
    fs::remove_file(tree.join("usr/sbin/link")).unwrap();
    let output = archive(PLATFORMS[0]).output().unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    for problem in [
        "usr/plugins/new: setuid",
        "usr/plugins/new: it belongs to no component",
        "usr/sbin/link: it is missing",
        "usr/plugins/ebpf: the policy starts it as ebpf, but it cannot be executed",
    ] {
        assert!(error.contains(problem), "{error}");
    }
    assert_eq!(error.lines().count(), 5, "{error}");
    // It belongs to no component either, and that has a line of its own.
    write(&tree, "usr/plugins/xen", "", 0o755);
    refused(
        &mut archive(PLATFORMS[0]),
        "usr/plugins/xen: the policy has it only for installations from source as xen, but it is there",
    );
    fs::remove_file(tree.join("usr/plugins/xen")).unwrap();
    fs::remove_file(tree.join("usr/lib/netdata/nd-manager/policy.json")).unwrap();
    refused(&mut archive(PLATFORMS[0]), "policy.json: No such file");
    let missing = small.path("nowhere");
    let mut step = self::archive(&small.definition, &missing, PLATFORMS[0], "v2.14.0", &out);
    refused(&mut step, "nowhere: No such file");
    for commit in ["HEAD", "0123456"] {
        let mut step = command(&[
            "archive",
            "--platform",
            PLATFORMS[0],
            "--version",
            "v2.14.0",
        ]);
        step.args(["--commit", commit]).arg("--tree").arg(&tree);
        step.arg("--components").arg(&small.definition);
        refused(step.arg("--out").arg(&out), "not the full hash");
    }
    assert!(!out.exists());
    small.is_tidy();

    fs::create_dir(&out).unwrap();
    let whole = small.tree("whole", PLATFORMS[0]);
    let mut again = self::archive(&small.definition, &whole, PLATFORMS[0], "v2.14.0", &out);
    refused(&mut again, "exists already");
    assert!(out.exists());
}

#[test]
fn archives_that_do_not_belong_together_are_refused() {
    let small = Small::new();
    let [amd64, arm] = small.archives("a", "v2.14.0");
    let out = small.path("release.json");
    let combine = |platforms: &[&Path]| combine(&small.definition, 1, platforms, &out);
    refused(
        &mut combine(&[&amd64]),
        "linux/arm/v6: its archives are missing",
    );
    refused(&mut combine(&[&amd64, &amd64]), "same platform");

    let [_, newer] = small.archives("b", "v2.14.1");
    refused(
        &mut combine(&[&amd64, &newer]),
        "it is of v2.14.1, others are of v2.14.0",
    );

    let tree = small.tree("policy", PLATFORMS[1]);
    write(
        &tree,
        "usr/lib/netdata/nd-manager/policy.json",
        r#"{"programs":{}}"#,
        0o644,
    );
    let other = small.path("other-policy");
    run(&mut archive(
        &small.definition,
        &tree,
        PLATFORMS[1],
        "v2.14.0",
        &other,
    ));
    refused(
        &mut combine(&[&amd64, &other]),
        "policy for nd-manager differs",
    );

    let edited = |change: &dyn Fn(&mut Value)| {
        let path = small.path("edited");
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        for entry in fs::read_dir(&arm).unwrap() {
            let file = entry.unwrap();
            fs::copy(file.path(), path.join(file.file_name())).unwrap();
        }
        edit(&path.join("platform.json"), change);
        path
    };
    let other = edited(&|list| list["commit"] = json!("f".repeat(40)));
    refused(&mut combine(&[&amd64, &other]), "it was built from ffff");
    let other = edited(&|list| list["platform"] = json!("linux/386"));
    refused(
        &mut combine(&[&amd64, &arm, &other]),
        "the definition has no platform linux/386",
    );
    // More than any file can have, which must not be reserved or overflow.
    for field in ["size", "unpacked_size", "entries"] {
        let other = edited(&|list| list["components"]["data"][field] = json!(u64::MAX));
        refused(
            &mut combine(&[&amd64, &other]),
            &format!("{field} is not between"),
        );
    }

    let list = fs::read_to_string(arm.join("platform.json")).unwrap();
    let mut changed: Value = serde_json::from_str(&list).unwrap();
    changed["components"]
        .as_object_mut()
        .unwrap()
        .remove("data");
    fs::write(arm.join("platform.json"), changed.to_string()).unwrap();
    refused(
        &mut combine(&[&amd64, &arm]),
        "does not list the components",
    );
    fs::write(arm.join("platform.json"), list).unwrap();

    let data = fs::read(arm.join("data.tar.zst")).unwrap();
    let mut flipped = data.clone();
    flipped[data.len() / 2] ^= 1;
    for damaged in [&data[1..], &flipped] {
        fs::write(arm.join("data.tar.zst"), damaged).unwrap();
        refused(&mut combine(&[&amd64, &arm]), "data.tar.zst is damaged");
    }
    fs::write(arm.join("data.tar.zst"), data).unwrap();
    assert!(!out.exists());
    small.is_tidy();
    run(&mut combine(&[&amd64, &arm]));
    refused(&mut combine(&[&amd64, &arm]), "exists already");

    fs::remove_file(&out).unwrap();
    let definition = fs::read_to_string(&small.definition).unwrap();
    fs::write(&small.definition, definition + "\n").unwrap();
    refused(&mut combine(&[&amd64, &arm]), "another definition");
}

#[test]
fn only_what_clients_accept_is_finished() {
    let small = Small::new();
    let gpg = Gpg::new();
    let [amd64, arm] = small.archives("a", "v2.14.0");
    let both: [&Path; 2] = [&amd64, &arm];
    let (document, out) = (small.path("release.json"), small.path("out"));
    run(&mut combine(&small.definition, 1, &both, &document));
    let signature = gpg.sign(&document);
    let bad = small.path("bad.sig");
    let with = |signature: &Path| finish(&gpg, &document, signature, &both, &out);

    let stranger = Gpg::new();
    fs::rename(&signature, small.path("good.sig")).unwrap();
    fs::rename(stranger.sign(&document), &bad).unwrap();
    refused(&mut with(&bad), "clients would refuse");
    let signature = small.path("good.sig");

    // Another document, an armored signature, and one over text instead of bytes.
    let other = small.path("other.json");
    fs::write(&other, "{}").unwrap();
    refused(&mut with(&gpg.sign(&other)), "clients would refuse");
    for option in ["--armor", "--textmode"] {
        let made = gpg.run(&[
            option,
            "--output",
            "-",
            "--detach-sign",
            document.to_str().unwrap(),
        ]);
        fs::write(&bad, made).unwrap();
        refused(&mut with(&bad), "clients would refuse");
    }

    // A valid document, but somebody formatted it before it was signed.
    let value: Value = serde_json::from_slice(&fs::read(&document).unwrap()).unwrap();
    fs::write(&other, value.to_string()).unwrap();
    refused(
        &mut finish(&gpg, &other, &gpg.sign(&other), &both, &out),
        "combine again",
    );

    refused(
        &mut finish(&gpg, &document, &signature, &[&amd64], &out),
        "archives of linux/arm/v6",
    );
    small.is_tidy();
    let archive = arm.join("agent.tar.zst");
    let data = fs::read(&archive).unwrap();
    fs::write(&archive, [&data[..], b"x"].concat()).unwrap();
    refused(&mut with(&signature), "agent.tar.zst");
    fs::write(&archive, data).unwrap();
    let file = small.path("out.tar");
    fs::write(&file, "").unwrap();
    refused(
        with(&signature).arg("--archive").arg(&file),
        "exists already",
    );
    for place in [out.join("x.tar"), small.path("out.new/x.tar")] {
        refused(
            with(&signature).arg("--archive").arg(place),
            "outside of the layout",
        );
    }
    assert!(!out.exists());
    small.is_tidy();
    let mut slash = out.clone().into_os_string();
    slash.push("/");
    run(&mut finish(
        &gpg,
        &document,
        &signature,
        &both,
        Path::new(&slash),
    ));
    refused(&mut with(&signature), "exists already");
    assert!(out.join("index.json").exists());
}

#[test]
fn a_test_can_do_without_a_platform() {
    let small = Small::new();
    let gpg = Gpg::new();
    let [amd64, arm] = small.archives("a", "v2.14.0");
    let document = small.path("release.json");
    run(combine(&small.definition, 1, &[&arm], &document).arg("--partial"));
    let text = fs::read_to_string(&document).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    // Nothing that is only for the missing platform.
    let components = value["components"].as_object().unwrap();
    assert!(components.keys().eq(["agent", "data"]));
    let signature = gpg.sign(&document);
    let out = small.path("out");
    let with = |platforms: &[&Path]| finish(&gpg, &document, &signature, platforms, &out);
    // Systems of the missing platform would believe that it has ended.
    refused(&mut with(&[&arm]), "only for tests");
    refused(
        with(&[&arm, &amd64]).arg("--partial"),
        "nothing for linux/amd64",
    );
    run(with(&[&arm]).arg("--partial"));
}

/// The document of another run over other programs is as good as the right one, but for its digest.
#[test]
fn only_what_was_combined_is_finished() {
    let small = Small::new();
    let gpg = Gpg::new();
    let mut made = Vec::new();
    for name in ["right", "wrong"] {
        let dirs = small.archives(name, "v2.14.0");
        let document = small.path(&format!("{name}.json"));
        let both = dirs.each_ref().map(PathBuf::as_path);
        let output = combine(&small.definition, 1, &both, &document)
            .output()
            .unwrap();
        assert!(output.status.success());
        let digest = String::from_utf8(output.stdout).unwrap();
        let digest = digest.strip_suffix('\n').unwrap().to_owned();
        assert_eq!(
            digest,
            Digest::of(&fs::read(&document).unwrap()).to_string()
        );
        made.push((digest, dirs, document));
    }
    let [(right, ..), (_, dirs, document)] = &made[..] else {
        unreachable!()
    };
    let out = small.path("out");
    let mut step = command(&["finish", "--fingerprint", &gpg.fingerprint]);
    step.arg("--public-key").arg(gpg.public());
    step.arg("--document").arg(document);
    step.arg("--signature").arg(gpg.sign(document));
    step.arg("--out").arg(&out).args(dirs);
    let output = step.output().unwrap();
    assert_eq!(output.status.code(), Some(2), "it must be said");
    refused(
        step.args(["--document-digest", right]),
        "reported another one",
    );
    assert!(!out.exists());
    small.is_tidy();
}

/// Replaces the archive of a component with one of this tree, and the list tells so.
fn replace(small: &Small, dir: &Path, name: &str, tree: &Path) {
    let layout = small.path("replace");
    let _ = fs::remove_dir_all(&layout);
    let mut builder = Builder::new(&layout).unwrap();
    let platform = PLATFORMS[0].to_owned().try_into().unwrap();
    let artifact = builder.component(name, &platform, tree).unwrap();
    let blob = layout.join("blobs/sha256").join(artifact.digest.hex());
    fs::copy(blob, dir.join(name).with_extension("tar.zst")).unwrap();
    edit(&dir.join("platform.json"), |list| {
        list["components"][name] = serde_json::to_value(&artifact).unwrap();
    });
}

/// Changes a file of the program. The policy in it stays as it is, byte for byte.
fn edit(file: &Path, change: impl FnOnce(&mut Value)) {
    type Fields = BTreeMap<String, Box<RawValue>>;
    let mut fields: Fields = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let policy = fields.remove("policy").unwrap();
    let mut value = serde_json::to_value(&fields).unwrap();
    change(&mut value);
    let mut fields: Fields = serde_json::from_str(&value.to_string()).unwrap();
    fields.insert("policy".into(), policy);
    fs::write(file, serde_json::to_vec_pretty(&fields).unwrap()).unwrap();
}

/// A list with the right digests can lie about everything else.
#[test]
fn the_contents_of_archives_are_checked() {
    const POLICY: &str = "usr/lib/netdata/nd-manager/policy.json";
    let small = Small::new();
    let whole = small.tree("whole", PLATFORMS[0]);
    let policy = fs::read(whole.join(POLICY)).unwrap();
    let out = small.path("release.json");
    // The component, what its archive has instead, and what is wrong with that.
    type Fill<'a> = &'a dyn Fn(&Path);
    let cases: [(&str, Fill, &str); 10] = [
        (
            "data",
            &|t| write(t, "usr/data/a", ARM, 0o755),
            "usr/data/a: it is a program for another",
        ),
        (
            "data",
            &|t| write(t, "usr/data/a", "#!/bin/sh", 0o644),
            "usr/data/a: it is a program, but",
        ),
        (
            "data",
            &|t| write(t, "usr/new", "", 0o644),
            "usr/new: it belongs to no component",
        ),
        (
            "data",
            &|t| write(t, "etc/x", "", 0o644),
            "etc/: configuration and state",
        ),
        (
            "data",
            &|t| fs::create_dir_all(t.join("usr/data")).unwrap(),
            "usr/data/: it is missing",
        ),
        (
            "data",
            &|t| write(t, "usr/sbin/agent", "", 0o755),
            "usr/sbin/agent is in another component too",
        ),
        (
            "agent",
            &|t| {
                write(t, POLICY, &policy, 0o644);
                write(t, "usr/sbin/agent", "", 0o644);
                symlink("agent", t.join("usr/sbin/link")).unwrap();
            },
            "usr/sbin/agent: the policy starts it as agent, but it cannot be executed",
        ),
        (
            "agent",
            &|t| {
                write(t, POLICY, r#"{"programs":{}}"#, 0o644);
                write(t, "usr/sbin/agent", "", 0o755);
                symlink("agent", t.join("usr/sbin/link")).unwrap();
            },
            "platform.json has another policy",
        ),
        (
            "agent",
            &|t| {
                write(t, POLICY, &policy, 0o644);
                write(t, "usr/sbin/agent", "", 0o755);
            },
            "usr/sbin/link: it is missing",
        ),
        (
            "ebpf",
            &|t| {
                write(t, "usr/plugins/ebpf", "", 0o755);
                write(t, "usr/data/other", "", 0o644);
            },
            "usr/data: ebpf has it, but it belongs to another component",
        ),
    ];
    for (number, (name, fill, reason)) in cases.into_iter().enumerate() {
        let [amd64, arm] = small.archives(&format!("a{number}"), "v2.14.0");
        let tree = small.path(&format!("instead{number}"));
        fs::create_dir(&tree).unwrap();
        fill(&tree);
        replace(&small, &amd64, name, &tree);
        let mut step = combine(&small.definition, 1, &[&amd64, &arm], &out);
        refused(&mut step, reason);
        assert!(!out.exists());
        small.is_tidy();
    }

    let [amd64, arm] = small.archives("b", "v2.14.0");
    fs::write(amd64.join("data.tar.zst"), "no archive").unwrap();
    edit(&amd64.join("platform.json"), |list| {
        let data = &mut list["components"]["data"];
        data["digest"] = json!(Digest::of(b"no archive"));
        data["size"] = json!(10);
    });
    let mut step = combine(&small.definition, 1, &[&amd64, &arm], &out);
    refused(&mut step, "cannot be decompressed");
    small.is_tidy();
}

/// The start of a program for 64-bit ARM.
const ARM: &[u8] = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x02\0\xb7\0";

/// The archives of the wrong build look the same in every other way.
#[test]
fn only_what_builds_reported_is_taken() {
    let small = Small::new();
    let mut made = Vec::new();
    for name in ["one", "two"] {
        let mut reported = Vec::new();
        let dirs = [0, 1].map(|i| {
            let tree = small.tree(&format!("{name}-tree{i}"), PLATFORMS[i]);
            let out = small.path(&format!("{name}{i}"));
            let mut step = archive(&small.definition, &tree, PLATFORMS[i], "v2.14.0", &out);
            let output = step.output().unwrap();
            let summary = String::from_utf8(output.stderr).unwrap();
            let line = format!("{} data: 5 files and directories, ", PLATFORMS[i]);
            assert!(summary.contains(&line), "{summary}");
            // Alone on this channel, for a script.
            let digest = String::from_utf8(output.stdout).unwrap();
            reported.push(digest.trim_end().to_owned());
            out
        });
        made.push((dirs, reported));
    }
    let combine = |dirs: [&Path; 2], digests: &[&String]| {
        let mut step = command(&["combine", "--first-release", "--created", "1"]);
        step.arg("--components").arg(&small.definition);
        for digest in digests {
            step.args(["--digest", digest]);
        }
        step.arg("--out").arg(small.path("release.json")).args(dirs);
        step
    };
    let (dirs, digests) = &made[0];
    let (others, _) = &made[1];
    let both = [dirs[0].as_path(), dirs[1].as_path()];
    let all = [&digests[0], &digests[1]];
    for mut step in [
        combine([&dirs[0], &others[1]], &all),
        combine(both, &all[..1]),
        combine(both, &[]),
    ] {
        refused(&mut step, "which no build has reported");
    }
    let third = Digest::of(b"").to_string();
    refused(
        &mut combine(both, &[all[0], all[1], &third]),
        "no directory has the platform.json with the digest",
    );
    // Even a test that names digests means them.
    refused(
        combine(both, &all[..1]).arg("--partial"),
        "which no build has reported",
    );
    run(&mut combine(both, &all));
}

#[test]
fn the_release_before_is_compared() {
    let small = Small::new();
    let first = small.path("first.json");
    let archives = small.archives("a", "v2.14.0");
    let dirs = archives.each_ref().map(PathBuf::as_path);
    let mut step = combine_next(&small.definition, 5, &dirs, &first);
    let output = step.output().unwrap();
    assert_eq!(output.status.code(), Some(2), "it must be said");
    run(step.arg("--first-release"));
    let before = small.path("before.json");
    fs::copy(&small.definition, &before).unwrap();

    let next = |name: &str, version: &str, created: u64, definition: &Path| {
        let archives = small.archives(name, version);
        let dirs = archives.each_ref().map(PathBuf::as_path);
        let out = small.path(&format!("{name}.json"));
        let mut step = combine_next(&small.definition, created, &dirs, &out);
        step.arg("--previous").arg(&first);
        step.arg("--previous-components").arg(definition);
        step
    };
    refused(&mut next("b", "v2.14.0", 5, &before), "which is not older");
    run(&mut next("c", "v2.14.0", 6, &before));

    // Half of the data gets a component of its own, and nobody thinks of those who have it.
    let mut definition: Value = serde_json::from_slice(&fs::read(&before).unwrap()).unwrap();
    definition["components"]["ebpf"]["replaces"] = json!([]);
    definition["components"]["b"] =
        json!({ "description": "B", "install": "default", "files": ["usr/data/b/c"] });
    fs::write(&small.definition, definition.to_string()).unwrap();
    let output = next("d", "v2.14.1", 1, &before).output().unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("ebpf: 'replaces' had bpf"), "{error}");
    assert_eq!(error.lines().count(), 2, "{error}");

    definition["components"]["ebpf"]["replaces"] = json!(["bpf"]);
    fs::write(&small.definition, definition.to_string()).unwrap();
    let output = next("e", "v2.14.1", 1, &before).output().unwrap();
    let summary = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{summary}");
    // One directory and one file less.
    for line in [
        "linux/amd64 data: 4 files and directories, 16000 bytes (-1 and -8)",
        "linux/arm/v6 b: 4 files and directories, 8 bytes (new)",
        "note: linux/amd64: usr/data/b/c: it moved from data to b, which must replace it",
    ] {
        assert!(summary.contains(line), "{line}: {summary}");
    }

    definition["components"]["agent"]["files"] =
        json!(["usr/lib/netdata/nd-manager/policy.json", "usr/sbin/agent"]);
    definition["components"]["data"]["files"] = json!(["usr/data/", "usr/sbin/link"]);
    fs::write(&small.definition, definition.to_string()).unwrap();
    refused(
        &mut next("g", "v2.14.1", 1, &before),
        "linux/amd64: usr/sbin/link: it moved from agent to data, which must be 'required'",
    );

    refused(
        &mut next("f", "v2.14.1", 1, &small.definition),
        &format!("take the one of commit {COMMIT}"),
    );
}

/// What `combine` checks could still be wrong in what `finish` made of it, so it installs that, on every platform.
#[test]
fn the_result_is_read_back() {
    let small = Small::new();
    let gpg = Gpg::new();
    for (i, platform) in PLATFORMS.iter().enumerate() {
        let dirs = small.archives(&format!("a{i}"), "v2.14.0");
        let both = dirs.each_ref().map(PathBuf::as_path);
        let document = small.path(&format!("release{i}.json"));
        run(&mut combine(&small.definition, 1, &both, &document));
        // The program 'agent' is in two components.
        let tree = small.path(&format!("twice{i}"));
        write(&tree, "usr/sbin/agent", "", 0o755);
        replace(&small, &dirs[i], "data", &tree);
        let list: Value =
            serde_json::from_slice(&fs::read(dirs[i].join("platform.json")).unwrap()).unwrap();
        edit(&document, |d| {
            d["components"]["data"]["platforms"][platform] = list["components"]["data"].clone();
        });
        // Its order of keys is not that of the program.
        let text: Document = serde_json::from_slice(&fs::read(&document).unwrap()).unwrap();
        fs::write(&document, serde_json::to_vec_pretty(&text).unwrap()).unwrap();
        let signature = gpg.sign(&document);
        let out = small.path("out");
        refused(
            &mut finish(&gpg, &document, &signature, &both, &out),
            "cannot be installed",
        );
        assert!(!out.exists());
        small.is_tidy();
    }
}

/// What systems without a network get.
#[test]
fn one_platform_can_be_taken_out() {
    let small = Small::new();
    let gpg = Gpg::new();
    let dirs = small.archives("a", "v2.14.0");
    let both = dirs.each_ref().map(PathBuf::as_path);
    let document = small.path("release.json");
    run(&mut combine(&small.definition, 1, &both, &document));
    let signature = gpg.sign(&document);
    let (layout, file) = (small.path("layout"), small.path("release.tar"));
    run(finish(&gpg, &document, &signature, &both, &layout)
        .arg("--archive")
        .arg(&file));
    let extract = |from: &Path, platform: &str, gpg: &Gpg, out: &Path| {
        let mut command = command(&["extract", "--platform", platform]);
        command.args(["--fingerprint", &gpg.fingerprint]);
        command.arg("--public-key").arg(gpg.public());
        command.arg("--release").arg(from).arg("--out").arg(out);
        command
    };

    let archives = |platform: usize| {
        let entries = fs::read_dir(&dirs[platform]).unwrap();
        let paths = entries.map(|e| e.unwrap().path());
        let paths = paths.filter(|p| p.extension().is_some_and(|e| e == "zst"));
        let names = paths.map(|p| Digest::of(&fs::read(p).unwrap()).hex().to_string());
        names.collect::<BTreeSet<_>>()
    };
    for (i, platform) in PLATFORMS.iter().enumerate() {
        let out = small.path(&format!("only{i}.tar"));
        run(&mut extract(&file, platform, &gpg, &out));
        let again = small.path(&format!("again{i}.tar"));
        run(&mut extract(&layout, platform, &gpg, &again));
        assert_eq!(fs::read(&out).unwrap(), fs::read(&again).unwrap());

        let one = small.path(&format!("only{i}"));
        tar::Archive::new(fs::File::open(&out).unwrap())
            .unpack(&one)
            .unwrap();
        let blobs = contents(&one.join("blobs/sha256"));
        let has = |name: &String| blobs.contains_key(Path::new(name));
        assert!(archives(i).iter().all(has));
        assert!(!archives(1 - i).difference(&archives(i)).any(has));
        // Tools for registries copy it, so everything that it names has to be there, and nothing else.
        let mut named = BTreeSet::new();
        let mut pending = vec![one.join("index.json")];
        while let Some(path) = pending.pop() {
            let list: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            let lists = ["manifests", "layers"]
                .iter()
                .map(|key| (*key, &list[*key]));
            for (key, entry) in
                lists.flat_map(|(k, l)| l.as_array().into_iter().flatten().map(move |e| (k, e)))
            {
                let digest = entry["digest"].as_str().unwrap().replace("sha256:", "");
                if key == "manifests" {
                    pending.push(one.join("blobs/sha256").join(&digest));
                }
                named.insert(digest);
            }
            if let Some(config) = list["config"]["digest"].as_str() {
                named.insert(config.replace("sha256:", ""));
            }
        }
        let names = blobs.keys().map(|p| p.to_str().unwrap().to_owned());
        assert_eq!(names.collect::<BTreeSet<_>>(), named);

        let signed = |path: &Path| Layout::open(path).unwrap().signed_document(None).unwrap();
        assert_eq!(signed(&out), signed(&layout));
        refused(&mut extract(&file, platform, &gpg, &out), "exists already");
    }

    let out = small.path("out.tar");
    refused(
        &mut extract(&file, "linux/arm64", &gpg, &out),
        "nothing for linux/arm64",
    );
    refused(
        &mut extract(&file, PLATFORMS[0], &Gpg::new(), &out),
        "clients would refuse this release",
    );
    // Only for the platform that has it.
    let only = archives(0).difference(&archives(1)).next().unwrap().clone();
    fs::write(layout.join("blobs/sha256").join(only), "damaged").unwrap();
    refused(
        &mut extract(&layout, PLATFORMS[0], &gpg, &out),
        "is damaged",
    );
    run(&mut extract(&layout, PLATFORMS[1], &gpg, &out));
    small.is_tidy();
}

/// gpg takes a subkey if there is one, and clients only take the primary key.
#[test]
fn a_key_with_subkeys_can_sign() {
    let small = Small::new();
    let gpg = Gpg::new();
    gpg.run(&[
        "--quick-add-key",
        &gpg.fingerprint,
        "rsa3072",
        "sign",
        "never",
    ]);
    fs::write(gpg.public(), gpg.run(&["--armor", "--export"])).unwrap();
    let [amd64, arm] = small.archives("a", "v2.14.0");
    let (document, out) = (small.path("release.json"), small.path("out"));
    run(&mut combine(
        &small.definition,
        1,
        &[&amd64, &arm],
        &document,
    ));
    let finish = |signature: &Path| finish(&gpg, &document, signature, &[&amd64, &arm], &out);
    refused(
        &mut finish(&gpg.sign(&document)),
        "--local-user 'FINGERPRINT!'",
    );
    let signature = small.path("primary.sig");
    let user = format!("{}!", gpg.fingerprint);
    let (to, from) = (signature.to_str().unwrap(), document.to_str().unwrap());
    gpg.run(&["--local-user", &user, "--output", to, "--detach-sign", from]);
    run(&mut finish(&signature));
}

#[test]
fn a_secret_key_can_sign_a_test() {
    let small = Small::new();
    let gpg = Gpg::new();
    let [amd64, arm] = small.archives("a", "v2.14.0");
    let document = small.path("release.json");
    run(&mut combine(
        &small.definition,
        1,
        &[&amd64, &arm],
        &document,
    ));
    let secret = small.path("secret");
    for armor in [&["--armor"][..], &[]] {
        fs::write(
            &secret,
            gpg.run(&[armor, &["--export-secret-keys"]].concat()),
        )
        .unwrap();
        let out = small.path(&format!("out{}", armor.len()));
        let mut step = command(&["finish", "--fingerprint", &gpg.fingerprint]);
        step.arg("--public-key").arg(gpg.public());
        step.arg("--document")
            .arg(&document)
            .arg("--secret-key")
            .arg(&secret);
        let digest = Digest::of(&fs::read(&document).unwrap()).to_string();
        step.args(["--document-digest", &digest]);
        run(step.arg("--out").arg(&out).args([&amd64, &arm]));
        assert!(out.join("index.json").exists());
    }
}
