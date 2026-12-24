// SPDX-License-Identifier: GPL-3.0-or-later

//! The signed releases of the tests.

use super::HOME;
use nd_release::builder::{Builder, export, sign};
use nd_release::document::{Component, Document, FORMAT, Install, Probe, TYPE};
use nd_release::{Platform, Version};
use pgp::composed::{Deserializable, KeyType, SecretKeyParamsBuilder, SignedSecretKey};
use pgp::ser::Serialize;
use pgp::types::KeyDetails;
use serde_json::value::RawValue;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const POLICY: &str =
    r#"{"programs":{"netdata":{"path":"usr/sbin/netdata","user":"netdata","max_args":9}}}"#;

/// What it does stands in a file of its release, or in one of the test that counts for all releases.
const AGENT: &str = r#"#!/bin/sh
root=${0%/usr/sbin/netdata}
name=$(cat "$root/name")
home=/opt/t/agent
log() { echo "$1 $name $2" >> "$home/log"; }
state() { echo "$1" > "$home/state.new"; mv "$home/state.new" "$home/state"; }
old=$(cat "$home/pid" 2>/dev/null)
if [ -n "$old" ] && [ "$old" != $$ ] && kill -0 "$old" 2>/dev/null; then log overlap; fi
state none
echo $$ > "$home/pid"
log start "$*"
trap 'log stop; state none; exit 0' TERM
nap() { sleep "$1" & wait $!; }
if [ -e "$root/usr/lib/netdata/breaks" ]; then nap 0.1; exit 3; fi
case $(cat /opt/t/behaviour 2>/dev/null || cat "$root/behaviour") in
  good) state ready ;;
  dies) nap 0.1; log dies; exit 3 ;;
  crashes) state ready; nap 0.3; log dies; kill -9 $$ ;;
  mute) ;;
  orphans) while :; do (sleep 0.05 &); sleep 0.05; done & state ready ;;
  chain) setsid /manager chain & state ready ;;
  quits) nap 0.1; exit 0 ;;
  hangs) state hangs ;;
  loads) state loading ;;
  slow) state loading; nap 1; state ready ;;
  stubborn) state ready; trap '' TERM ;;
  leaves) state ready; nap 0.5; log leaves; state none; exit 0 ;;
  litters) setsid sleep 4321 & nap 0.2; exit 3 ;;
  accident)
    if [ -e "$home/accident" ]; then state ready; else touch "$home/accident"; exit 7; fi ;;
esac
while :; do nap 0.2; done
"#;

const CLI: &str = r#"#!/bin/sh
[ "$*" = ping ] || exit 9
# The dead do not answer.
kill -0 "$(cat /opt/t/agent/pid)" 2>/dev/null || exit 255
case $(cat /opt/t/agent/state) in
  ready) exit 0 ;;
  loading) exit 1 ;;
  hangs) sleep 100 ;;
esac
exit 255
"#;

pub struct Spec {
    /// Its layout is in the directory with this name.
    pub name: &'static str,
    pub version: &'static str,
    pub created: u64,
    pub behaviour: &'static str,
    pub oldest_rollback: &'static str,
    pub minimum_manager: &'static str,
    pub policy: &'static str,
    /// The one in its files.
    pub other_policy: Option<&'static str>,
    pub extra: &'static [&'static str],
    /// Its key, and whether its Agent is built for this platform.
    pub is_ours: bool,
    pub is_for_us: bool,
}

/// The size of the component 'big', which no two releases share.
pub const BIG: usize = 2 << 20;

const fn spec(name: &'static str, version: &'static str, behaviour: &'static str) -> Spec {
    Spec {
        name,
        version,
        created: 1_798_000_000,
        behaviour,
        oldest_rollback: "v2.13.0",
        minimum_manager: "v2.14.0",
        policy: POLICY,
        other_policy: None,
        extra: &["apps", "gpu", "manual"],
        is_ours: true,
        is_for_us: true,
    }
}

const PLUGINS: &[&str] = &[
    "apps",
    "chartsd",
    "dashboard",
    "debugfs",
    "dem",
    "ebpf",
    "ebpf-code-legacy",
    "go",
    "ip-intel-data",
    "ipmi",
    "netflow",
    "network-viewer",
    "nfacct",
    "novel",
    "otel",
    "perf",
    "pythond",
    "scripts",
    "slabinfo",
    "systemd-journal",
];

const SPECS: &[Spec] = &[
    spec("old", "v2.13.0", "good"),
    spec("r1", "v2.14.0", "good"),
    spec("r2", "v2.14.1", "good"),
    spec("r3", "v2.14.2", "good"),
    spec("dies", "v2.14.1", "dies"),
    Spec {
        created: 1_798_000_001,
        ..spec("repaired", "v2.14.1", "good")
    },
    spec("crashes", "v2.14.1", "crashes"),
    spec("litters", "v2.14.1", "litters"),
    spec("mute", "v2.14.1", "mute"),
    spec("hangs", "v2.14.1", "hangs"),
    spec("loads", "v2.14.1", "loads"),
    spec("slow", "v2.14.1", "slow"),
    spec("stubborn", "v2.14.1", "stubborn"),
    spec("leaves", "v2.14.1", "leaves"),
    spec("accident", "v2.14.1", "accident"),
    spec("bad", "v2.14.3", "dies"),
    spec("r4", "v2.14.4", "good"),
    spec("worse", "v2.14.5", "dies"),
    spec("major", "v3.0.0", "good"),
    spec("nightly", "v2.14.0-5-nightly", "good"),
    Spec {
        oldest_rollback: "v2.14.1",
        ..spec("floor", "v2.14.2", "good")
    },
    Spec {
        oldest_rollback: "v2.14.1",
        ..spec("floordies", "v2.14.1", "dies")
    },
    Spec {
        minimum_manager: "v2.14.3",
        ..spec("later", "v2.14.3", "good")
    },
    Spec {
        policy: r#"{"programs":{"netdata":{"path":"usr/sbin/netdata","user":"netdata","wings":2}}}"#,
        ..spec("strange", "v2.14.1", "good")
    },
    Spec {
        other_policy: Some(r#"{"programs":{}}"#),
        ..spec("faulty", "v2.14.1", "good")
    },
    Spec {
        extra: &["gpu", "manual", "fresh", "elsewhere"],
        ..spec("others", "v2.14.1", "good")
    },
    Spec {
        extra: &["apps", "gpu", "manual", "part"],
        ..spec("parted", "v2.14.1", "good")
    },
    Spec {
        extra: &["gpu", "manual", "renamed"],
        ..spec("renamed", "v2.14.1", "good")
    },
    spec("quits", "v2.14.1", "quits"),
    Spec {
        extra: &["apps", "gpu", "manual", "breaks"],
        ..spec("breaking", "v2.14.1", "good")
    },
    Spec {
        extra: &["apps", "gpu", "manual", "linked"],
        ..spec("linked", "v2.14.1", "good")
    },
    Spec {
        extra: &["apps", "gpu", "manual", "big"],
        ..spec("big", "v2.14.1", "good")
    },
    Spec {
        extra: &["apps", "gpu", "manual", "big"],
        ..spec("bigger", "v2.14.2", "good")
    },
    Spec {
        extra: &["apps", "gpu", "manual", "big"],
        ..spec("unusable", "v2.14.1", "good")
    },
    Spec {
        created: 1_700_000_000,
        ..spec("ancient", "v2.14.0", "good")
    },
    // For the packages: the plugins that have a component now, and one that is new.
    Spec {
        extra: PLUGINS,
        ..spec("p300", "v3.0.0", "good")
    },
    Spec {
        extra: PLUGINS,
        ..spec("p301", "v3.0.1", "good")
    },
    Spec {
        is_ours: false,
        ..spec("forged", "v2.14.1", "good")
    },
    Spec {
        is_for_us: false,
        ..spec("elsewhere", "v2.14.1", "good")
    },
];

/// As the updater of a system without packages gets it.
const MANIFEST: &str = "netdata-x86_64-v3.0.1.gz.run 1234 0123456789abcdef\n";

pub fn layout(name: &str) -> String {
    format!("{HOME}/releases/{name}")
}

pub fn tar(name: &str) -> String {
    format!("{HOME}/releases/{name}.tar")
}

fn new_key() -> SignedSecretKey {
    SecretKeyParamsBuilder::default()
        .key_type(KeyType::Rsa(2048))
        .can_sign(true)
        .primary_user_id("Test <test@example.com>".into())
        .build()
        .unwrap()
        .generate(&mut rand::rng())
        .unwrap()
}

pub fn make() {
    let (key, other) = (new_key(), new_key());
    let public = key.to_public_key();
    let home = Path::new(HOME);
    fs::write(
        home.join("fingerprint"),
        public.primary_key.fingerprint().to_string(),
    )
    .unwrap();
    let armored = public.to_armored_string(Default::default()).unwrap();
    fs::write(home.join("key"), armored).unwrap();
    fs::write(home.join("secret"), key.to_bytes().unwrap()).unwrap();
    fs::write(home.join("manifest"), MANIFEST).unwrap();
    for (name, key) in [("manifest.sig", &key), ("manifest.other", &other)] {
        fs::write(home.join(name), sign(key, MANIFEST.as_bytes()).unwrap()).unwrap();
    }
    for spec in SPECS {
        build(spec, if spec.is_ours { &key } else { &other });
    }
    export(Path::new(&layout("r2")), Path::new(&tar("r2"))).unwrap();
}

/// Signs a file with the key of the releases.
pub fn sign_file(file: &str, signature: &str) {
    let secret = fs::read(Path::new(HOME).join("secret")).unwrap();
    let key = SignedSecretKey::from_bytes(&secret[..]).unwrap();
    fs::write(signature, sign(&key, &fs::read(file).unwrap()).unwrap()).unwrap();
}

/// All that nd-manager needs on a system that the test does not own.
pub fn prepare() {
    fs::create_dir_all(Path::new(HOME).join("releases")).unwrap();
    let agent = Path::new(HOME).join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::set_permissions(agent, PermissionsExt::from_mode(0o777)).unwrap();
    make();
    super::system::programs(
        &["/proc/self/exe", "nd-manager"],
        &["/proc/self/exe", "downloader"],
    );
    super::system::times(&[
        ("trial", 2000),
        ("answer", 5000),
        ("silence", 60_000),
        ("loading", 60_000),
        ("stop", 30_000),
        ("patience", 60_000),
        ("lock", 10_000),
        ("first_retry", 2000),
        ("longest_first_retry", 4000),
    ]);
}

/// The start of a program with a loader, which is all that the tests need of it.
fn linked(loader: &str) -> Vec<u8> {
    let mut program = fs::read("/proc/self/exe").unwrap();
    // Class, byte order and machine are those of this system.
    program.truncate(20);
    program.resize(120, 0);
    program[32] = 64;
    program[56] = 1;
    program[64] = 3;
    program[72] = 120;
    program[96] = loader.len() as u8 + 1;
    program.extend(loader.as_bytes());
    program.push(0);
    program
}

fn write(path: PathBuf, content: &str, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
}

fn build(spec: &Spec, key: &SignedSecretKey) {
    let here = Platform::of_this_system().remove(0);
    let elsewhere: Platform = "linux/s390x".to_owned().try_into().unwrap();
    let path = PathBuf::from(layout(spec.name));
    let mut builder = Builder::new(&path).unwrap();
    let trees = path.with_extension("trees");
    let version: Version = spec.version.parse().unwrap();

    let tree = trees.join("agent");
    write(tree.join("usr/sbin/netdata"), AGENT, 0o755);
    write(tree.join("usr/sbin/netdatacli"), CLI, 0o755);
    write(tree.join("name"), spec.name, 0o644);
    write(tree.join("behaviour"), spec.behaviour, 0o644);
    let policy = spec.other_policy.unwrap_or(spec.policy);
    write(
        tree.join("usr/lib/netdata/nd-manager/policy.json"),
        policy,
        0o644,
    );
    let mut component = |name: &str, install: Install, requires: &[&str], tree: &Path| {
        let is_here = name != "elsewhere" && (spec.is_for_us || name != "agent");
        let platform = if is_here { &here } else { &elsewhere };
        let mut artifact = builder.component(name, platform, tree).unwrap();
        if spec.name == "unusable" && name == "apps" {
            // Its digest is right, and nobody can unpack it.
            artifact.entries = 1;
        }
        let component = Component {
            description: format!("the {name} of the test"),
            install,
            requires: requires.iter().map(|r| r.to_string()).collect(),
            replaces: match name {
                // It was split off.
                "part" | "renamed" => ["apps".to_owned()].into(),
                _ => BTreeSet::new(),
            },
            platforms: [(platform.clone(), artifact)].into(),
        };
        (name.to_owned(), component)
    };
    let mut components = vec![component("agent", Install::Required, &[], &tree)];
    for name in spec.extra {
        let tree = trees.join(name);
        // All the same but for some, so that releases share archives.
        write(tree.join("usr/lib/netdata").join(name), name, 0o644);
        if *name == "linked" {
            let plugin = tree.join("usr/libexec/netdata/plugins.d/linked.plugin");
            write(plugin.clone(), "", 0o755);
            fs::write(plugin, linked(&format!("{HOME}/loader"))).unwrap();
        }
        if *name == "big" {
            let mut noise = vec![0; BIG];
            rand::Rng::fill_bytes(&mut rand::rng(), &mut noise);
            fs::write(tree.join("usr/lib/netdata/noise"), noise).unwrap();
        }
        let (install, requires): (_, &[&str]) = match *name {
            "gpu" => (
                Install::Detected(vec![Probe::Path(format!("{HOME}/gpu"))]),
                &[],
            ),
            "manual" if spec.extra.contains(&"apps") => (Install::Manual, &["apps"]),
            "manual" | "breaks" | "linked" => (Install::Manual, &[]),
            _ => (Install::Default, &[]),
        };
        components.push(component(name, install, requires, &tree));
    }
    let document = Document {
        r#type: TYPE.into(),
        format: FORMAT,
        version,
        channel: version.channel(),
        created: spec.created,
        oldest_rollback: spec.oldest_rollback.parse().unwrap(),
        minimum_manager: spec.minimum_manager.parse().unwrap(),
        components: components.into_iter().collect(),
        retired: ["apps"]
            .iter()
            .filter(|name| !spec.extra.contains(name) && !spec.extra.contains(&"renamed"))
            .map(|name| (name.to_string(), "Use 'fresh'.".to_owned()))
            .collect(),
        policy: RawValue::from_string(spec.policy.into()).unwrap(),
        annotations: Default::default(),
    };
    builder
        .finish(&document, |data| sign(key, data))
        .unwrap_or_else(|e| panic!("{}: {e}", spec.name));
}
