// SPDX-License-Identifier: GPL-3.0-or-later

//! The steps from built trees to a signed release, as the build system runs them, on different machines:
//!
//! 1. [`archive`] turns the tree of one platform into archives, where it was built;
//! 2. [`combine`] writes the release document for the archives of all platforms;
//! 3. a detached signature of that document is made where the key is: `gpg --detach-sign`;
//! 4. [`finish`] checks the signature, writes the OCI layout, and reads all of it back as a client does.
//!
//! Every step writes to a new directory or file, and removes it if it fails. The same input gives the same bytes, except
//! for the signature.

use super::definition::Definition;
use super::{BuildError, Builder, Result, export, pack, sign, tree};
use crate::digest::Digest;
use crate::document::{Artifact, Component, Document, FORMAT, MAX_SIZE, Platform, TYPE};
use crate::layout::{Layout, SignedDocument};
use crate::release::Release;
use crate::signature::{KeyRing, MAX_SIZE as MAX_SIGNATURE_SIZE};
use crate::store::Store;
use crate::version::{Version, Wanted};
use pgp::composed::{Deserializable, SignedSecretKey};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// Where a tree has the policy of nd-manager.
const POLICY: &str = "usr/lib/netdata/nd-manager/policy.json";

/// What [`archive`] says about the archives next to it.
const LIST: &str = "platform.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archives {
    version: Version,
    platform: Platform,
    /// Of the definition of the components, which must be the same in all steps.
    definition: Digest,
    components: BTreeMap<String, Artifact>,
    policy: Box<RawValue>,
}

/// The part of the policy that names files. All of it is checked by nd-manager's own tests: it depends on this crate, so
/// this crate cannot depend on it.
#[derive(Deserialize)]
struct Policy {
    programs: BTreeMap<String, Program>,
}

#[derive(Deserialize)]
struct Program {
    path: String,
}

/// Where the signature comes from.
pub enum Signature {
    /// `gpg --detach-sign` made it.
    File(PathBuf),
    /// A key without a password, for tests.
    SecretKey(PathBuf),
}

/// Makes the archives of one platform from a built tree.
pub fn archive(
    tree: &Path,
    platform: &Platform,
    version: Version,
    definition: &Path,
    level: i32,
    jobs: usize,
    out: &Path,
) -> Result<()> {
    let data = read(definition, MAX_SIZE)?;
    let definition = Definition::parse(&data)?;
    if !definition.platforms.contains_key(platform) {
        return refuse(format!("the definition has no platform {platform}"));
    }
    let mut problems = Vec::new();
    let entries = tree::check(tree, platform, &mut problems)?;
    let parts = definition.assign(platform, &entries, &mut problems);
    let policy = fs::read_to_string(tree.join(POLICY))
        .inspect_err(|e| problems.push(format!("{POLICY}: {e}")))
        .unwrap_or_default();
    if !policy.is_empty() {
        let named: Policy = serde_json::from_str(&policy)
            .map_err(|e| BuildError::Refused(format!("{POLICY}: {e}")))?;
        for (name, program) in &named.programs {
            if let Err(reason) = definition.check_program(platform, &program.path, &entries) {
                problems.push(format!(
                    "{}: the policy starts it as {name}, but {reason}",
                    program.path
                ));
            }
        }
    }
    if !problems.is_empty() {
        return Err(BuildError::Problems {
            what: format!("{} cannot become a release for {platform}", tree.display()),
            problems,
        });
    }
    let policy = RawValue::from_string(policy.trim().to_owned())
        .map_err(|e| BuildError::Refused(format!("{POLICY}: {e}")))?;

    create(out, || {
        let components = pack_all(tree, &parts, level, jobs, out)?;
        let list = Archives {
            version,
            platform: platform.clone(),
            definition: Digest::of(&data),
            components,
            policy,
        };
        write(&out.join(LIST), &json(&list)?)
    })
}

/// Packs the components side by side, the large ones first.
fn pack_all(
    tree: &Path,
    parts: &BTreeMap<&str, Vec<PathBuf>>,
    level: i32,
    jobs: usize,
    out: &Path,
) -> Result<BTreeMap<String, Artifact>> {
    let mut waiting = Vec::new();
    for (name, names) in parts {
        let mut size = 0;
        for name in names {
            size += tree.join(name).symlink_metadata()?.len();
        }
        waiting.push((size, *name, names));
    }
    waiting.sort_unstable();
    let waiting = Mutex::new(waiting);
    let work = || {
        let mut done = Vec::new();
        loop {
            let next = waiting.lock().expect("no other thread panics").pop();
            let Some((_, name, names)) = next else {
                return Ok(done);
            };
            let (archive, unpacked_size, entries) = pack(tree, names, level)?;
            write(&archive_path(out, name), &archive)?;
            let artifact = Artifact {
                digest: Digest::of(&archive),
                size: archive.len() as u64,
                unpacked_size,
                entries,
            };
            done.push((name.to_owned(), artifact));
        }
    };
    let done: Result<Vec<Vec<_>>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..jobs.max(1)).map(|_| scope.spawn(work)).collect();
        let results = threads.into_iter().map(|t| t.join());
        results
            .map(|r| r.unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    });
    Ok(done?.into_iter().flatten().collect())
}

/// Writes the document of a release from what [`archive`] made for each platform.
///
/// `created` orders builds of the same version. With `partial`, platforms can be missing: for a test, not for users.
pub fn combine(
    platforms: &[PathBuf],
    definition: &Path,
    created: u64,
    partial: bool,
    out: &Path,
) -> Result<()> {
    let data = read(definition, MAX_SIZE)?;
    let definition = Definition::parse(&data)?;
    let builds = read_lists(platforms)?;
    let Some((_, first)) = builds.values().next() else {
        return refuse("there are no archives of any platform".into());
    };
    let mut problems = Vec::new();
    for platform in definition.platforms.keys() {
        if !partial && !builds.contains_key(platform) {
            problems.push(format!("{platform}: its archives are missing"));
        }
    }
    for (platform, (dir, build)) in &builds {
        let mut problem = |text: String| problems.push(format!("{}: {text}", dir.display()));
        if build.definition != Digest::of(&data) {
            problem("it was made with another definition of the components".into());
            continue;
        }
        if build.version != first.version {
            problem(format!(
                "it is of {}, others are of {}",
                build.version, first.version
            ));
        }
        if build.policy.get() != first.policy.get() {
            problem("its policy for nd-manager differs from that of other platforms".into());
        }
        if !build.components.keys().eq(definition.built(platform)) {
            problem(format!("{LIST} does not list the components of {platform}"));
        }
        for (name, artifact) in &build.components {
            if let Err(e) = read_archive(dir, name, artifact) {
                problem(e.to_string());
            }
        }
    }
    let version = first.version;
    if definition.minimum_manager > version {
        problems.push(format!(
            "minimum_manager is {}, but the package of {version} must be able to run this release",
            definition.minimum_manager
        ));
    }
    if !problems.is_empty() {
        return Err(BuildError::Problems {
            what: "these archives do not make a release".into(),
            problems,
        });
    }

    let mut components = BTreeMap::new();
    for (name, part) in definition.components {
        let artifact = |(platform, (_, build)): (&Platform, &(&Path, Archives))| {
            Some((platform.clone(), build.components.get(&name)?.clone()))
        };
        let platforms: BTreeMap<_, _> = builds.iter().filter_map(artifact).collect();
        if partial && platforms.is_empty() {
            continue;
        }
        let component = Component {
            description: part.description,
            install: part.install,
            requires: part.requires,
            replaces: part.replaces,
            platforms,
        };
        components.insert(name, component);
    }
    let document = Document {
        r#type: TYPE.into(),
        format: FORMAT,
        version,
        channel: version.channel(),
        created,
        oldest_rollback: definition.oldest_rollback,
        minimum_manager: definition.minimum_manager,
        components,
        retired: definition.retired,
        policy: first.policy.clone(),
        annotations: BTreeMap::new(),
    };
    let document = json(&document)?;
    Document::parse(&document, definition.minimum_manager)?;
    if out.exists() {
        return refuse(format!("{} exists already", out.display()));
    }
    write(out, &document)
}

/// Writes the OCI layout of a signed release, and optionally the same as one file for systems without a network. Then
/// reads back what it wrote, as a client does.
pub fn finish(
    document: &Path,
    signature: &Signature,
    key: (&str, &Path),
    platforms: &[PathBuf],
    out: &Path,
    archive: Option<&Path>,
) -> Result<()> {
    let document = read(document, MAX_SIZE)?;
    let signature = match signature {
        Signature::File(path) => read(path, MAX_SIGNATURE_SIZE)?,
        Signature::SecretKey(path) => {
            let (key, _) = SignedSecretKey::from_reader_single(
                File::open(path).map_err(|e| file_error(path, e))?,
            )
            .map_err(|e| BuildError::Sign(format!("{}: {e}", path.display())))?;
            sign(&key, &document)?
        }
    };
    let (fingerprint, public) = key;
    let public = read(public, MAX_SIZE)?;
    let keys = KeyRing::new(&[(fingerprint, &String::from_utf8_lossy(&public))])
        .map_err(|e| BuildError::Refused(e.to_string()))?;
    // The oldest manager that the release is for reads it here.
    let manager = serde_json::from_slice::<Document>(&document)
        .map_err(|e| BuildError::Refused(format!("this is not a release document: {e}")))?
        .minimum_manager;
    let signed = SignedDocument {
        document,
        signature,
    };
    let release = verify(signed.clone(), &keys, manager)?;
    let builds = read_lists(platforms)?;
    let components = &release.document().components;
    for (platform, (dir, _)) in &builds {
        if !components
            .values()
            .any(|c| c.platforms.contains_key(platform))
        {
            return refuse(format!(
                "{}: the document has nothing for {platform}",
                dir.display()
            ));
        }
    }
    if let Some(archive) = archive.filter(|a| a.exists()) {
        return refuse(format!("{} exists already", archive.display()));
    }

    create(out, || {
        let mut builder = Builder::new(out)?;
        for (name, component) in components {
            for (platform, artifact) in &component.platforms {
                let Some((dir, _)) = builds.get(platform) else {
                    return refuse(format!("the archives of {platform} are missing"));
                };
                let data = read_archive(dir, name, artifact)?;
                builder.archive(
                    name,
                    platform,
                    &data,
                    artifact.unpacked_size,
                    artifact.entries,
                )?;
            }
        }
        builder.finish(release.document(), |data| {
            if data != signed.document {
                return Err(BuildError::Sign(
                    "the document was written by another version of this program, combine again"
                        .into(),
                ));
            }
            Ok(signed.signature.clone())
        })?;
        let scratch = with_suffix(out, ".check");
        read_back(out, &signed, &keys, manager, &scratch)?;
        let Some(archive) = archive else {
            return Ok(());
        };
        export(out, archive)
            .and_then(|()| read_back(archive, &signed, &keys, manager, &scratch))
            .inspect_err(|_| _ = fs::remove_file(archive))
    })
}

fn verify(signed: SignedDocument, keys: &KeyRing, manager: Version) -> Result<Release> {
    Release::verify(signed, keys, manager, SystemTime::now()).map_err(|e| {
        BuildError::Refused(format!(
            "clients would refuse this release: {e}. Sign exactly the file that 'combine' wrote, with: gpg --detach-sign"
        ))
    })
}

/// Installs all components of every platform from the finished layout.
fn read_back(
    layout: &Path,
    signed: &SignedDocument,
    keys: &KeyRing,
    manager: Version,
    scratch: &Path,
) -> Result<()> {
    let error = |e: &dyn std::error::Error| {
        BuildError::Refused(format!("{} cannot be installed: {e}", layout.display()))
    };
    let layout = Layout::open(layout).map_err(|e| error(&e))?;
    let found = layout.signed_document(None).map_err(|e| error(&e))?;
    if (&found.document, &found.signature) != (&signed.document, &signed.signature) {
        return refuse("the layout holds another document than the one that was signed".into());
    }
    let release = verify(found, keys, manager)?;
    let document = release.document();
    let components = document.components.iter();
    let platforms: BTreeSet<&Platform> = components.flat_map(|(_, c)| c.platforms.keys()).collect();
    for platform in platforms {
        let components = document.components.iter();
        let chosen: BTreeSet<String> = components
            .filter(|(_, c)| c.platforms.contains_key(platform))
            .map(|(name, _)| name.clone())
            .collect();
        create(scratch, || {
            let selection = release
                .select(&chosen, std::slice::from_ref(platform))
                .map_err(|e| error(&e))?;
            let wanted = Wanted {
                channel: document.channel,
                rollback: None,
            };
            let mut store = Store::open(&scratch.join("store"), manager).map_err(|e| error(&e))?;
            store.check(&release, wanted).map_err(|e| error(&e))?;
            let id = store
                .install(&release, &selection, &layout)
                .map_err(|e| error(&e))?;
            store.activate(&id, &chosen, wanted).map_err(|e| error(&e))
        })?;
        fs::remove_dir_all(scratch)?;
    }
    Ok(())
}

/// What [`archive`] made, by platform.
fn read_lists(dirs: &[PathBuf]) -> Result<BTreeMap<Platform, (&Path, Archives)>> {
    let mut builds = BTreeMap::new();
    for dir in dirs {
        let path = dir.join(LIST);
        let build: Archives = serde_json::from_slice(&read(&path, MAX_SIZE)?)
            .map_err(|e| BuildError::Refused(format!("{}: {e}", path.display())))?;
        if let Some((other, _)) = builds.insert(build.platform.clone(), (dir.as_path(), build)) {
            return refuse(format!(
                "{} and {} are for the same platform",
                other.display(),
                dir.display()
            ));
        }
    }
    Ok(builds)
}

fn read_archive(dir: &Path, name: &str, artifact: &Artifact) -> Result<Vec<u8>> {
    let path = archive_path(dir, name);
    let data = read(&path, artifact.size)?;
    if data.len() as u64 != artifact.size || Digest::of(&data) != artifact.digest {
        return refuse(format!("{} is damaged or of another build", path.display()));
    }
    Ok(data)
}

fn archive_path(dir: &Path, component: &str) -> PathBuf {
    dir.join(format!("{component}.tar.zst"))
}

/// Makes a new directory and what belongs into it, or nothing.
fn create(dir: &Path, fill: impl FnOnce() -> Result<()>) -> Result<()> {
    fs::create_dir(dir).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => {
            BuildError::Refused(format!("{} exists already", dir.display()))
        }
        _ => file_error(dir, e),
    })?;
    fill().inspect_err(|_| _ = fs::remove_dir_all(dir))
}

fn json(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(value).map_err(|e| BuildError::Refused(e.to_string()))
}

fn read(path: &Path, most: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)
        .and_then(|file| file.take(most + 1).read_to_end(&mut data))
        .map_err(|e| file_error(path, e))?;
    if data.len() as u64 > most {
        return Err(BuildError::File {
            path: path.to_owned(),
            reason: format!("it is larger than {most} bytes"),
        });
    }
    Ok(data)
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    fs::write(path, data).map_err(|e| file_error(path, e))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn file_error(path: &Path, e: io::Error) -> BuildError {
    BuildError::File {
        path: path.to_owned(),
        reason: e.to_string(),
    }
}

fn refuse<T>(reason: String) -> Result<T> {
    Err(BuildError::Refused(reason))
}
