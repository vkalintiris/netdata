// SPDX-License-Identifier: GPL-3.0-or-later

//! The steps from built trees to a signed release, as the build system runs them, on different machines:
//!
//! 1. [`archive`] turns the tree of one platform into archives, where it was built;
//! 2. [`combine`] writes the release document for the archives of all platforms;
//! 3. a detached signature of that document is made where the key is: `gpg --detach-sign`;
//! 4. [`finish`] checks the signature, writes the OCI layout, and reads all of it back as a client does;
//! 5. [`extract`] writes the same for one platform, which is what a system without a network needs.
//!
//! The document may change on its way to the key too, and nothing after the signature could undo that. So [`combine`]
//! reports its digest, for whoever signs to compare before, and [`finish`] asks for it.
//!
//! The signature vouches for everything, so [`combine`] trusts nothing that it is given: the archives came from other
//! machines. It checks their contents as [`archive`] checked the tree, and takes the digests of the lists that these
//! machines report another way.
//!
//! Every step writes to a new directory or file, which gets its name last, and removes it if it fails. The same input
//! gives the same bytes, except for the signature.

use super::definition::Definition;
use super::history::{self, Previous};
use super::{
    BuildError, Builder, Result, at, export, pack, parse_document, sign, tree, walk, write,
};
use crate::digest::Digest;
use crate::document::{Artifact, Component, Document, FORMAT, MAX_SIZE, Platform, TYPE};
use crate::layout::{Layout, LayoutError, SignedDocument};
use crate::release::Release;
use crate::signature::{KeyRing, MAX_SIZE as MAX_SIGNATURE_SIZE};
use crate::store::{MergeError, Store, merge};
use crate::sys::{DIR_MODE, Dir, IoError};
use crate::unpack::unpack;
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
    /// What the tree was built from.
    commit: String,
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
    #[serde(default)]
    only_from_source: bool,
}

/// Where the signature comes from.
pub enum Signature {
    /// `gpg --detach-sign` made it.
    File(PathBuf),
    /// A key without a password, for tests.
    SecretKey(PathBuf),
}

/// What [`combine`] compares the archives with.
pub struct Expected {
    /// Of the lists of all platforms, as [`archive`] returned them.
    pub lists: BTreeSet<Digest>,
    /// The document of the release before, and the definition that it was made with. Only the first release has none.
    pub previous: Option<(PathBuf, PathBuf)>,
    /// Platforms can be missing, and the digests of their lists: for a test, not for users.
    pub partial: bool,
}

/// Makes the archives of one platform from a built tree. Returns the digest of their list, and a summary.
pub fn archive(
    tree: &Path,
    platform: &Platform,
    (version, commit): (Version, &str),
    definition: &Path,
    level: i32,
    jobs: usize,
    out: &Path,
) -> Result<(Digest, String)> {
    let is_hash = matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit());
    if !is_hash {
        return refuse(format!("{commit:?} is not the full hash of a commit"));
    }
    let data = read(definition, MAX_SIZE)?;
    let definition = Definition::parse(&data)?;
    if !definition.platforms.contains_key(platform) {
        return refuse(format!("the definition has no platform {platform}"));
    }
    let mut problems = Vec::new();
    let (parts, policy) = inspect(tree, platform, &definition, &mut problems)?;
    no_problems(
        || format!("{} cannot become a release for {platform}", tree.display()),
        problems,
    )?;
    let policy =
        RawValue::from_string(policy).map_err(|e| BuildError::Refused(format!("{POLICY}: {e}")))?;

    let mut summary = String::new();
    let mut digest = None;
    place(out, |out| {
        fs::create_dir(out).map_err(at(out))?;
        let components = pack_all(tree, &parts, level, jobs, out)?;
        for (name, artifact) in &components {
            summary += &format!("{platform} {name}: {}\n", amount(artifact));
        }
        let list = json(&Archives {
            version,
            platform: platform.clone(),
            commit: commit.to_owned(),
            definition: Digest::of(&data),
            components,
            policy,
        })?;
        digest = Some(Digest::of(&list));
        write(&out.join(LIST), &list)
    })?;
    Ok((digest.expect("the list was written"), summary))
}

/// Finds what is wrong with the files of a platform. Returns those of each component, and the policy.
fn inspect<'a>(
    tree: &Path,
    platform: &Platform,
    definition: &'a Definition,
    problems: &mut Vec<String>,
) -> Result<(BTreeMap<&'a str, Vec<PathBuf>>, String)> {
    let entries = tree::check(tree, platform, problems)?;
    let parts = definition.assign(platform, &entries, problems);
    definition.check_links(&parts, &entries, problems);
    let policy = match fs::read_to_string(tree.join(POLICY)) {
        Ok(text) => text.trim().to_owned(),
        Err(e) => {
            problems.push(format!("{POLICY}: {e}"));
            return Ok((parts, String::new()));
        }
    };
    match serde_json::from_str::<Policy>(&policy) {
        Err(e) => problems.push(format!("{POLICY}: {e}")),
        Ok(named) => {
            for (name, program) in &named.programs {
                let path = &program.path;
                let (expected, checked) = if program.only_from_source {
                    (
                        "has it only for installations from source",
                        definition.check_program_from_source(path, &entries),
                    )
                } else {
                    (
                        "starts it",
                        definition.check_program(platform, path, &entries),
                    )
                };
                if let Err(reason) = checked {
                    problems.push(format!(
                        "{path}: the policy {expected} as {name}, but {reason}"
                    ));
                }
            }
        }
    }
    Ok((parts, policy))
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
            let path = tree.join(name);
            size += path.symlink_metadata().map_err(at(&path))?.len();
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

/// Writes the document of a release from what [`archive`] made for each platform. Returns its digest, and a summary.
///
/// `created` orders builds of the same version.
pub fn combine(
    platforms: &[PathBuf],
    definition: &Path,
    created: u64,
    expected: &Expected,
    out: &Path,
) -> Result<(Digest, String)> {
    let data = read(definition, MAX_SIZE)?;
    let definition = Definition::parse(&data)?;
    let previous = match &expected.previous {
        Some((document, definition)) => Some(Previous::new(
            &read(document, MAX_SIZE)?,
            &read(definition, MAX_SIZE)?,
        )?),
        None => None,
    };
    vacant(out)?;
    let builds = read_lists(platforms)?;
    let Some(first) = builds.values().next().map(|b| &b.list) else {
        return refuse("there are no archives of any platform".into());
    };

    let mut problems = Vec::new();
    for platform in definition.platforms.keys() {
        if !expected.partial && !builds.contains_key(platform) {
            problems.push(format!("{platform}: its archives are missing"));
        }
    }
    for list in &expected.lists {
        if !builds.values().any(|b| b.digest == *list) {
            problems.push(format!(
                "no directory has the {LIST} with the digest {list}"
            ));
        }
    }
    for (platform, build) in &builds {
        let mut problem = |text: String| problems.push(format!("{}: {text}", build.dir.display()));
        let list = &build.list;
        let is_optional = expected.partial && expected.lists.is_empty();
        if !is_optional && !expected.lists.contains(&build.digest) {
            problem(format!(
                "its {LIST} has the digest {}, which no build has reported",
                build.digest
            ));
        }
        if !definition.platforms.contains_key(platform) {
            problem(format!("the definition has no platform {platform}"));
            continue;
        }
        if list.definition != Digest::of(&data) {
            problem("it was made with another definition of the components".into());
            continue;
        }
        if list.version != first.version {
            problem(format!(
                "it is of {}, others are of {}",
                list.version, first.version
            ));
        }
        if list.commit != first.commit {
            problem(format!(
                "it was built from {}, others from {}",
                list.commit, first.commit
            ));
        }
        if list.policy.get() != first.policy.get() {
            problem("its policy for nd-manager differs from that of other platforms".into());
        }
        if !list.components.keys().eq(definition.built(platform)) {
            problem(format!("{LIST} does not list the components of {platform}"));
        }
    }
    let version = first.version;
    if definition.minimum_manager > version {
        problems.push(format!(
            "minimum_manager is {}, but the package of {version} must be able to run this release",
            definition.minimum_manager
        ));
    }
    let what = || "these archives do not make a release".to_owned();
    no_problems(what, problems)?;

    let mut components = BTreeMap::new();
    for (name, part) in &definition.components {
        let artifact = |(platform, build): (&Platform, &Build)| {
            Some((platform.clone(), build.list.components.get(name)?.clone()))
        };
        let platforms: BTreeMap<_, _> = builds.iter().filter_map(artifact).collect();
        if expected.partial && platforms.is_empty() {
            continue;
        }
        let component = Component {
            description: part.description.clone(),
            install: part.install.clone(),
            requires: part.requires.clone(),
            replaces: part.replaces.clone(),
            platforms,
        };
        components.insert(name.clone(), component);
    }
    let mut annotations = BTreeMap::from([
        (history::COMMIT.into(), first.commit.clone()),
        (history::DEFINITION.into(), Digest::of(&data).to_string()),
    ]);
    if expected.partial {
        annotations.insert(history::PARTIAL.into(), "true".into());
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
        retired: definition.retired.clone(),
        policy: first.policy.clone(),
        annotations,
    };
    let text = json(&document)?;
    Document::parse(&text, definition.minimum_manager)?;
    let mut problems = Vec::new();
    if let Some(previous) = &previous {
        let before = previous.document.build();
        if before >= document.build() {
            problems.push(format!(
                "the release before is {} of {}, which is not older than {version} of {created}",
                before.version, before.created
            ));
        }
        problems.extend(previous.check(&document, &definition));
    }

    // The limits of the archives are known to be sane by now.
    let scratch = with_suffix(out, ".check");
    let mut notes = String::new();
    for (platform, build) in &builds {
        let files = build.check_contents(platform, &definition, &scratch, &mut problems)?;
        if let Some(previous) = &previous {
            let (moved, unclear) = previous.moved(&document, &definition, platform, &files);
            problems.extend(moved.into_iter().map(|m| format!("{platform}: {m}")));
            for text in unclear {
                notes += &format!("note: {platform}: {text}. Ignore this if the file is new\n");
            }
        }
    }
    no_problems(what, problems)?;
    place(out, |out| write(out, &text))?;
    let summary = compare(&document, previous.map(|p| p.document).as_ref()) + &notes;
    Ok((Digest::of(&text), summary))
}

impl Build<'_> {
    /// Unpacks all archives as clients do, and applies the rules for a tree to the result. Returns the names of all files.
    fn check_contents(
        &self,
        platform: &Platform,
        definition: &Definition,
        scratch: &Path,
        problems: &mut Vec<String>,
    ) -> Result<Vec<String>> {
        let failed = |e: IoError| BuildError::Refused(e.to_string());
        with_scratch(scratch, || {
            let root = Dir::open(scratch).map_err(failed)?;
            let tree = root.make_dir("tree", DIR_MODE).map_err(failed)?;
            let mut contents = BTreeMap::new();
            let mut is_whole = true;
            for (name, artifact) in &self.list.components {
                let mut problem = |text: String| {
                    is_whole = false;
                    problems.push(text);
                };
                let data = match read_archive(self.dir, name, artifact) {
                    Ok(data) => data,
                    Err(e) => {
                        problem(e.to_string());
                        continue;
                    }
                };
                let part = root.make_dir("part", DIR_MODE).map_err(failed)?;
                let path = archive_path(self.dir, name);
                if let Err(e) = unpack(&data[..], artifact, &part, &mut io::sink()) {
                    problem(format!("{}: {e}", path.display()));
                }
                match merge(&part, &tree, Path::new("")) {
                    Ok(()) => {}
                    Err(MergeError::Io(e)) => return Err(failed(e)),
                    Err(MergeError::Conflict(file)) => problem(format!(
                        "{}: {} is in another component too",
                        path.display(),
                        file.display()
                    )),
                }
                contents.insert(name, walk(part.path())?);
                root.remove("part").map_err(failed)?;
            }
            // More would only follow from this.
            if !is_whole {
                return Ok(Vec::new());
            }

            let mut found = Vec::new();
            let (parts, policy) = inspect(tree.path(), platform, definition, &mut found)?;
            for (name, files) in &contents {
                let own = parts.get(name.as_str()).map_or(&[][..], Vec::as_slice);
                if let Some(file) = files.iter().find(|f| own.binary_search(f).is_err()) {
                    found.push(format!(
                        "{}: {name} has it, but it belongs to another component",
                        file.display()
                    ));
                }
            }
            if policy != self.list.policy.get() {
                found.push(format!("{POLICY}: {LIST} has another policy"));
            }
            let dir = self.dir.display();
            problems.extend(found.into_iter().map(|text| format!("{dir}: {text}")));
            let files = contents.into_values().flatten();
            Ok(files
                .filter(|file| !tree.join(file).symlink_metadata().is_ok_and(|m| m.is_dir()))
                .map(|file| file.display().to_string())
                .collect())
        })
    }
}

/// Lists what the components of all platforms hold, and the difference to the release before.
fn compare(now: &Document, before: Option<&Document>) -> String {
    let artifacts = |document: &Document| -> BTreeMap<(Platform, String), Artifact> {
        let components = document.components.iter();
        components
            .flat_map(|(name, component)| {
                let platforms = component.platforms.iter();
                platforms.map(|(p, a)| ((p.clone(), name.clone()), a.clone()))
            })
            .collect()
    };
    let mut earlier = before.map(artifacts).unwrap_or_default();
    let mut text = String::new();
    for ((platform, name), artifact) in artifacts(now) {
        text += &format!("{platform} {name}: {}", amount(&artifact));
        let difference = |now: u64, then: u64| i128::from(now) - i128::from(then);
        match earlier.remove(&(platform, name)) {
            Some(then) => {
                text += &format!(
                    " ({:+} and {:+})",
                    difference(artifact.entries, then.entries),
                    difference(artifact.unpacked_size, then.unpacked_size)
                );
            }
            None if before.is_some() => text += " (new)",
            None => {}
        }
        text += "\n";
    }
    for ((platform, name), artifact) in earlier {
        text += &format!("{platform} {name}: gone, had {}\n", amount(&artifact));
    }
    text
}

fn amount(artifact: &Artifact) -> String {
    format!(
        "{} files and directories, {} bytes",
        artifact.entries, artifact.unpacked_size
    )
}

/// Writes the OCI layout of a signed release, and optionally the same as one file for systems without a network. Then
/// reads back what it wrote, as a client does.
///
/// The document comes with the digest that [`combine`] returned. One that lacks platforms is only for tests, so somebody
/// has to say that this is one.
pub fn finish(
    (document, digest): (&Path, &Digest),
    partial: bool,
    signature: &Signature,
    key: (&str, &Path),
    platforms: &[PathBuf],
    out: &Path,
    archive: Option<&Path>,
) -> Result<()> {
    let path = document;
    let document = read(path, MAX_SIZE)?;
    let found = Digest::of(&document);
    if found != *digest {
        return refuse(format!(
            "{} has the digest {found}, and 'combine' reported another one. If it was signed, that signature must not get out",
            path.display()
        ));
    }
    let signature = match signature {
        Signature::File(path) => read(path, MAX_SIGNATURE_SIZE)?,
        Signature::SecretKey(path) => {
            let (key, _) = SignedSecretKey::from_reader_single(File::open(path).map_err(at(path))?)
                .map_err(|e| BuildError::Sign(format!("{}: {e}", path.display())))?;
            sign(&key, &document)?
        }
    };
    let (fingerprint, public) = key;
    let public = read(public, MAX_SIZE)?;
    let keys = KeyRing::new(&[(fingerprint, &String::from_utf8_lossy(&public))])
        .map_err(|e| BuildError::Refused(e.to_string()))?;
    // The oldest manager that the release is for reads it here.
    let parsed = parse_document(&document)?;
    if parsed.annotations.contains_key(history::PARTIAL) && !partial {
        return refuse("this release was combined with --partial, so it is only for tests".into());
    }
    let manager = parsed.minimum_manager;
    let signed = SignedDocument {
        document,
        signature,
    };
    let release = verify(signed.clone(), &keys, manager)?;
    let builds = read_lists(platforms)?;
    let components = &release.document().components;
    for (platform, build) in &builds {
        if !components
            .values()
            .any(|c| c.platforms.contains_key(platform))
        {
            return refuse(format!(
                "{}: the document has nothing for {platform}",
                build.dir.display()
            ));
        }
    }

    let fill = |layout: &Path| {
        write_layout(
            layout,
            &release,
            &signed,
            None,
            |name, platform, artifact| {
                let Some(build) = builds.get(platform) else {
                    return refuse(format!("the archives of {platform} are missing"));
                };
                read_archive(build.dir, name, artifact)
            },
        )
    };
    let scratch = with_suffix(out, ".check");
    let check = |layout: &Path| read_back(layout, &keys, manager, None, &scratch);
    place_layout(out, archive, fill, check)
}

/// Writes a finished release again as one file, with the archives of one platform only. It is a complete layout, because
/// only its index is another one, and nobody signs that: clients go by the document.
pub fn extract(
    from: &Path,
    platform: &Platform,
    (fingerprint, public): (&str, &Path),
    out: &Path,
) -> Result<()> {
    let public = read(public, MAX_SIZE)?;
    let keys = KeyRing::new(&[(fingerprint, &String::from_utf8_lossy(&public))])
        .map_err(|e| BuildError::Refused(e.to_string()))?;
    let error = |e: LayoutError| BuildError::Refused(format!("{}: {e}", from.display()));
    let source = Layout::open(from).map_err(error)?;
    let signed = source.signed_document(None).map_err(error)?;
    let manager = parse_document(&signed.document)?.minimum_manager;
    let release = verify(signed.clone(), &keys, manager)?;
    let components = &release.document().components;
    if !components
        .values()
        .any(|c| c.platforms.contains_key(platform))
    {
        return refuse(format!(
            "{}: the release has nothing for {platform}",
            from.display()
        ));
    }

    vacant(out)?;
    let layout = with_suffix(out, ".layout");
    with_scratch(&layout, || {
        write_layout(
            &layout,
            &release,
            &signed,
            Some(platform),
            |name, _, artifact| {
                let mut data = Vec::new();
                source
                    .blob(&artifact.digest)
                    .map_err(error)?
                    .take(artifact.size + 1)
                    .read_to_end(&mut data)
                    .map_err(at(from))?;
                if data.len() as u64 != artifact.size || Digest::of(&data) != artifact.digest {
                    return refuse(format!(
                        "{}: the archive of {name} is damaged",
                        from.display()
                    ));
                }
                Ok(data)
            },
        )?;
        place(out, |file| {
            export(&layout, file)?;
            let scratch = with_suffix(out, ".check");
            read_back(file, &keys, manager, Some(platform), &scratch)
        })
    })
}

/// Fills a new layout with a signed release, for all platforms or only for one.
fn write_layout(
    layout: &Path,
    release: &Release,
    signed: &SignedDocument,
    only: Option<&Platform>,
    archive: impl Fn(&str, &Platform, &Artifact) -> Result<Vec<u8>>,
) -> Result<()> {
    let mut builder = Builder::new(layout)?;
    for (name, component) in &release.document().components {
        for (platform, artifact) in &component.platforms {
            if only.is_some_and(|only| only != platform) {
                continue;
            }
            let data = archive(name, platform, artifact)?;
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
                "the document was written by another version of this program, combine again".into(),
            ));
        }
        Ok(signed.signature.clone())
    })
}

/// Makes a layout, and optionally the same as one file. They get their names when both are checked.
fn place_layout(
    out: &Path,
    archive: Option<&Path>,
    fill: impl FnOnce(&Path) -> Result<()>,
    check: impl Fn(&Path) -> Result<()>,
) -> Result<()> {
    vacant(out)?;
    if let Some(archive) = archive {
        vacant(archive)?;
        // Nothing of the output is there yet, so a directory that is there is not in it.
        let parent = archive.parent().filter(|p| !p.as_os_str().is_empty());
        let parent = parent.unwrap_or(Path::new("."));
        if !parent.is_dir() {
            return refuse(format!(
                "{}: this directory must exist, and be outside of the layout",
                parent.display()
            ));
        }
    }
    place(out, |layout| {
        fill(layout)?;
        check(layout)?;
        let Some(archive) = archive else {
            return Ok(());
        };
        place(archive, |file| {
            export(layout, file)?;
            check(file)
        })
    })
}

fn verify(signed: SignedDocument, keys: &KeyRing, manager: Version) -> Result<Release> {
    Release::verify(signed, keys, manager, SystemTime::now()).map_err(|e| {
        BuildError::Refused(format!(
            "clients would refuse this release: {e}. Sign exactly the file that 'combine' wrote, with the primary key: gpg --local-user 'FINGERPRINT!' --detach-sign"
        ))
    })
}

/// Installs all components of every platform, or of the only one, from the finished layout.
fn read_back(
    layout: &Path,
    keys: &KeyRing,
    manager: Version,
    only: Option<&Platform>,
    scratch: &Path,
) -> Result<()> {
    let error = |e: &dyn std::error::Error| {
        BuildError::Refused(format!("{} cannot be installed: {e}", layout.display()))
    };
    let layout = Layout::open(layout).map_err(|e| error(&e))?;
    let signed = layout.signed_document(None).map_err(|e| error(&e))?;
    let release = verify(signed, keys, manager)?;
    let document = release.document();
    let components = document.components.iter();
    let platforms: BTreeSet<&Platform> = components
        .flat_map(|(_, c)| c.platforms.keys())
        .filter(|platform| only.is_none_or(|only| only == *platform))
        .collect();
    for platform in platforms {
        let components = document.components.iter();
        let chosen: BTreeSet<String> = components
            .filter(|(_, c)| c.platforms.contains_key(platform))
            .map(|(name, _)| name.clone())
            .collect();
        with_scratch(scratch, || {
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
    }
    Ok(())
}

/// What [`archive`] made for one platform.
struct Build<'a> {
    dir: &'a Path,
    /// Of the file that has the list.
    digest: Digest,
    list: Archives,
}

fn read_lists(dirs: &[PathBuf]) -> Result<BTreeMap<Platform, Build<'_>>> {
    let mut builds: BTreeMap<Platform, Build> = BTreeMap::new();
    for dir in dirs {
        let path = dir.join(LIST);
        let data = read(&path, MAX_SIZE)?;
        let list: Archives = serde_json::from_slice(&data)
            .map_err(|e| BuildError::Refused(format!("{}: {e}", path.display())))?;
        let build = Build {
            dir,
            digest: Digest::of(&data),
            list,
        };
        if let Some(other) = builds.insert(build.list.platform.clone(), build) {
            return refuse(format!(
                "{} and {} are for the same platform",
                other.dir.display(),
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

/// Makes a file or directory, which gets its name when it is complete. Whatever interrupts this, nothing looks finished
/// that is not.
fn place(path: &Path, make: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    vacant(path)?;
    let new = with_suffix(path, NEW);
    make(&new)
        .and_then(|()| fs::rename(&new, path).map_err(at(path)))
        .inspect_err(|_| remove(&new))
}

/// What the name of an output ends with until it is complete.
const NEW: &str = ".new";

/// Refuses an output that is there, also what an interrupted run left of it.
fn vacant(path: &Path) -> Result<()> {
    for path in [path, &with_suffix(path, NEW)] {
        if path.symlink_metadata().is_ok() {
            return refuse(format!("{} exists already", path.display()));
        }
    }
    Ok(())
}

/// Makes a directory for as long as the work in it takes.
fn with_scratch<T>(dir: &Path, work: impl FnOnce() -> Result<T>) -> Result<T> {
    fs::create_dir(dir).map_err(at(dir))?;
    let result = work();
    remove(dir);
    result
}

/// If this fails, what stays does not look finished, and there may be an error to report that matters more.
fn remove(path: &Path) {
    let _ = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
}

fn json(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(value).map_err(|e| BuildError::Refused(e.to_string()))
}

fn read(path: &Path, most: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)
        .and_then(|file| file.take(most.saturating_add(1)).read_to_end(&mut data))
        .map_err(at(path))?;
    if data.len() as u64 > most {
        return Err(BuildError::File {
            path: path.to_owned(),
            reason: format!("it is larger than {most} bytes"),
        });
    }
    Ok(data)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    // Without a slash at the end.
    let mut name = path.components().as_path().as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Reports everything that is wrong at once.
fn no_problems(what: impl FnOnce() -> String, problems: Vec<String>) -> Result<()> {
    if problems.is_empty() {
        return Ok(());
    }
    Err(BuildError::Problems {
        what: what(),
        problems,
    })
}

fn refuse<T>(reason: String) -> Result<T> {
    Err(BuildError::Refused(reason))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn nothing_looks_finished_before_it_is() {
        let temp = tempfile::tempdir().unwrap();
        let out = temp.path().join("out");
        let file = temp.path().join("out.tar");
        let fill = |layout: &Path| {
            fs::create_dir(layout).map_err(at(layout))?;
            write(&layout.join("index.json"), b"{}")
        };
        // Which check fails, if any.
        for bad in [Some(0), Some(1), None] {
            let checked = RefCell::new(Vec::new());
            let check = |path: &Path| {
                assert!(path.exists() && !out.exists() && !file.exists());
                checked
                    .borrow_mut()
                    .push(path.file_name().unwrap().to_owned());
                if bad == Some(checked.borrow().len() - 1) {
                    return refuse("bad".into());
                }
                Ok(())
            };
            let result = place_layout(&out, Some(&file), fill, check);
            assert_eq!(result.is_ok(), bad.is_none());
            let all = ["out.new", "out.tar.new"];
            assert_eq!(checked.into_inner(), all[..bad.map_or(2, |n| n + 1)]);
            let left = fs::read_dir(temp.path()).unwrap().count();
            assert_eq!(left, if bad.is_some() { 0 } else { 2 });
        }
        assert!(out.join("index.json").exists() && file.exists());
    }

    /// Somebody has to look at what an interrupted run left.
    #[test]
    fn what_is_there_stays() {
        let temp = tempfile::tempdir().unwrap();
        let out = temp.path().join("out");
        for name in ["out", "out.new"] {
            let path = temp.path().join(name);
            fs::write(&path, "old").unwrap();
            let error = place(&out, |_| panic!("made")).unwrap_err().to_string();
            assert!(
                error.ends_with(&format!("{name} exists already")),
                "{error}"
            );
            assert_eq!(fs::read(&path).unwrap(), b"old");
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn a_large_file_is_not_read() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, "12345").unwrap();
        for most in [5, u64::MAX] {
            assert_eq!(read(&path, most).unwrap(), b"12345");
        }
        assert!(
            read(&path, 4)
                .unwrap_err()
                .to_string()
                .contains("larger than 4 bytes")
        );
    }
}
