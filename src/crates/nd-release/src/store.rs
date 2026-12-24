// SPDX-License-Identifier: GPL-3.0-or-later

//! The releases on disk, and which one is active.
//!
//! ```text
//! lock                          held by the one process that may change the store
//! state.json                    what was chosen, the rollback target and floor, and a change in progress
//! current -> releases/ID/tree   the active release
//! releases/ID/release.json      the signed document, and release.sig, its signature
//! releases/ID/components.json   the components chosen from it, and the digests of their archives
//! releases/ID/files             the files of all components with their digests
//! releases/ID/tree/             the files themselves, as hard links to those of the components
//! components/HEX/files          the files of one archive, which is named by its digest
//! components/HEX/tree/          the unpacked archive
//! staging/                      work in progress, deleted whenever a change begins
//! ```
//!
//! Releases with the same archive share its files. Programs start from `tree` of a release and not through `current`,
//! so an update never mixes versions.
//!
//! All of it must be on one file system that keeps what is written to it. In a container this means a volume: overlayfs
//! cannot move a directory that came with the image, so a release that did could never be removed.
//!
//! # Invariants
//!
//! They hold after a crash or a loss of power at any point:
//!
//! 1. What is in `components` and `releases` is complete, came from a verified release, and is on disk. Everything is
//!    made in `staging`, flushed, and moved in one step. It is moved back in one step before it is deleted.
//! 2. `current` is absent or leads to a release in `releases`. It is replaced in one step, and nothing else decides
//!    which release is active.
//! 3. The floor is at least the `oldest_rollback` of every release that was ever active. It is raised before a release
//!    can run, because it may change the data on disk as soon as it does.
//! 4. The rollback target, if there is one, is in `releases`. Only a crash while a changed one is replaced can leave it
//!    missing, until it is installed again.
//! 5. One process changes the store at a time.
//! 6. `state.json` is there before anything else, so a store without it has lost it.
//! 7. The components of the active release are those that were chosen and what these need, and so are those of the
//!    rollback target. The choice changes in the same step as the release, or alone if the components stay the same.
//!
//! Invariants 3, 4 and 7 involve two files, `current` and `state.json`, which cannot change together. So `state.json`
//! first records which release is to become active and what will be true then. Whether it did is read from `current`,
//! when the store is opened and at the start of every change.
//!
//! A process may die between a move and the flush that makes it last. The next one sees the move, but a loss of power
//! would still undo it, so each flushes the directories before it relies on what is in them.
//!
//! # Changes from outside
//!
//! Only root can write to the store, so signatures are not verified again, and one that has expired since does not keep
//! an installed release from running. But administrators edit files and disks fail. Because releases share files, such a
//! change would live on through every update, so an archive is compared with its list of files before a new release
//! uses it, and is unpacked again if it differs. [`Store::verify`] compares a release. Activation does not: the way back
//! must be open when things are broken.
//!
//! Without `state.json` nobody knows how old a release may still read the data, so nothing is activated until an
//! administrator asks for [`Store::repair`]. Nobody knows what was chosen either. All that is installed counts as chosen
//! then: later releases may keep more than anybody asked for, but lose nothing.

use crate::digest::Digest;
use crate::document::{self, Artifact, Document, DocumentError, Essentials, Origin};
use crate::files::{self, FileChange, Files};
use crate::layout::{Layout, LayoutError, SignedDocument};
use crate::release::{Release, ReleaseId, Selection, complete};
use crate::signature::MAX_SIZE as MAX_SIGNATURE_SIZE;
use crate::sys::{self, DIR_MODE, Dir, IoError, Kind, Space};
use crate::unpack::{UnpackError, unpack};
use crate::version::{Build, Refused, Version, Wanted, admit};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{DirBuilder, File};
use std::io::{self, BufWriter, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

const LOCK: &str = "lock";
const STATE: &str = "state.json";
const NEW_STATE: &str = "state.json.new";
const CURRENT: &str = "current";
const NEW_CURRENT: &str = "current.new";
const RELEASES: &str = "releases";
const COMPONENTS: &str = "components";
const STAGING: &str = "staging";

const DOCUMENT: &str = "release.json";
const SIGNATURE: &str = "release.sig";
const SELECTED: &str = "components.json";
const FILES: &str = "files";
const TREE: &str = "tree";

const FILE_MODE: u32 = 0o644;
const STATE_FORMAT: u64 = 1;
const MAX_STATE_SIZE: u64 = 1 << 20;

/// What a file or directory may take besides its contents: the unused rest of its last block, or its entry.
const ENTRY_SPACE: u64 = 4096;
/// Left free for the rest of the system.
const RESERVE: Space = Space {
    bytes: 64 << 20,
    files: 1024,
};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("another process is changing the installation, try again when it has finished")]
    Locked,
    #[error("{} can be changed by others than its owner, so nothing in it can be trusted: correct its owner and mode", .0.display())]
    NotPrivate(PathBuf),
    #[error(
        "not enough free space in {}: {} MiB needed, {} MiB free", .path.display(), .needed.div_ceil(1 << 20), .free >> 20
    )]
    NoSpace {
        path: PathBuf,
        needed: u64,
        free: u64,
    },
    #[error("not enough free inodes in {}: {needed} needed, {free} free", .path.display())]
    NoInodes {
        path: PathBuf,
        needed: u64,
        free: u64,
    },
    #[error("component {component}: {source}")]
    Layout {
        component: String,
        source: LayoutError,
    },
    #[error("component {component}: {source}")]
    Unpack {
        component: String,
        source: UnpackError,
    },
    #[error("component {component} has {}, which another component has too", .path.display())]
    Conflict { component: String, path: PathBuf },
    #[error("the components were chosen from another release")]
    OtherRelease,
    #[error("release {0} was not installed for this choice of components")]
    OtherChoice(ReleaseId),
    #[error("release {0} is not installed")]
    NotInstalled(ReleaseId),
    #[error(transparent)]
    Refused(#[from] Refused),
    #[error("{}: {source}", .path.display())]
    Document {
        path: PathBuf,
        source: DocumentError,
    },
    #[error(
        "{} was written by a later version of the 'netdata' package: update the package with the system's package manager", .0.display()
    )]
    TooNew(PathBuf),
    #[error(
        "{} is damaged ({reason}): repair the installation, which keeps the installed releases", .path.display()
    )]
    Damaged { path: PathBuf, reason: String },
    #[error(
        "{} is damaged ({reason}): install this release again; if it is the active one, repair the installation first", .path.display()
    )]
    DamagedRelease { path: PathBuf, reason: String },
    #[error(
        "{} cannot be removed, because it came with the image of this container: keep the whole installation on a volume", .0.display()
    )]
    NotOnVolume(PathBuf),
    #[error(transparent)]
    Io(#[from] IoError),
}

impl StoreError {
    /// Whether [`Store::repair`] helps, or a new installation of the release.
    pub fn is_damage(&self) -> bool {
        matches!(
            self,
            StoreError::Damaged { .. } | StoreError::DamagedRelease { .. }
        )
    }
}

type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    /// What was asked for of the active release, without what came along. Empty if none is active.
    chosen: BTreeSet<String>,
    previous: Option<Previous>,
    floor: Option<Version>,
}

/// The release to return to, and what was chosen of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Previous {
    release: ReleaseId,
    chosen: BTreeSet<String>,
}

/// What will be true once a release is active.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    release: ReleaseId,
    then: Record,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    format: u64,
    now: Record,
    pending: Option<Pending>,
}

impl State {
    fn new(now: Record, pending: Option<Pending>) -> Self {
        State {
            format: STATE_FORMAT,
            now,
            pending,
        }
    }
}

/// A release in the store.
#[derive(Clone, Debug)]
pub struct Installed {
    pub id: ReleaseId,
    pub build: Build,
    /// See [`Document::oldest_rollback`].
    pub oldest_rollback: Version,
    /// See [`Document::policy`].
    pub policy: Box<RawValue>,
    /// The version of the 'netdata' package that the release asks for, if this one is older. It can be so after the
    /// package was replaced by an older one. The release should still be started, because no monitoring is worse, but
    /// the administrator should be told to update the package.
    pub needs_manager: Option<String>,
    /// The names of the components and the digests of their archives.
    pub components: BTreeMap<String, Digest>,
    /// The directory with the files of all components. It does not change while the release is installed.
    pub tree: PathBuf,
    /// Of the document.
    digest: Digest,
    /// All components of the release, also those that are not installed.
    pub(crate) origins: BTreeMap<String, Origin>,
}

impl Installed {
    /// The components with their own directories, which have the same files as [`Installed::tree`].
    pub fn trees(&self) -> impl Iterator<Item = (&str, PathBuf)> {
        let store = self.tree.ancestors().nth(3);
        let all = store.expect("see target()").join(COMPONENTS);
        let components = self.components.iter();
        components.map(move |(name, digest)| (name.as_str(), all.join(digest.hex()).join(TREE)))
    }
}

/// The store, open for changes. Nobody else can open it until this is dropped.
#[derive(Debug)]
pub struct Store {
    root: Dir,
    releases: Dir,
    components: Dir,
    staging: Dir,
    manager: Version,
    _lock: File,
}

impl Store {
    /// Opens the store, creates it if it is not there, and completes or undoes what a crash interrupted. The parent
    /// directory must exist.
    pub fn open(path: &Path, manager: Version) -> Result<Self> {
        let store = Self::lock(path, manager)?;
        store.recover()?;
        Ok(store)
    }

    fn lock(path: &Path, manager: Version) -> Result<Self> {
        let created = match DirBuilder::new().mode(DIR_MODE).create(path) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(IoError::new("create", path, e).into()),
        };
        let root = open_root(path)?;
        if created {
            root.set_owner(DIR_MODE)?;
        }
        let lock = root.lock(LOCK).map_err(|e| {
            if e.is(Errno::WOULDBLOCK) {
                StoreError::Locked
            } else {
                e.into()
            }
        })?;
        Ok(Store {
            releases: root.open_or_make_dir(RELEASES, DIR_MODE)?,
            components: root.open_or_make_dir(COMPONENTS, DIR_MODE)?,
            // Not even its names are for others until they are complete.
            staging: root.open_or_make_dir(STAGING, 0o700)?,
            root,
            manager,
            _lock: lock,
        })
    }

    /// Opens a store that [`Store::open`] calls damaged. Only for an administrator who asked for it.
    ///
    /// It makes a new record from what can still be read. The new floor is never lower than one that is still legible,
    /// than the `oldest_rollback` of any installed release, or than the version of a release whose document cannot be
    /// read. It may be higher than it was. The choice of components and the rollback target are kept only if the record
    /// was intact. Otherwise all installed components count as chosen.
    ///
    /// If the active release cannot be told or read, none is active afterwards, and the administrator must choose one of
    /// [`Store::releases`]. Installing a release again replaces it if it is damaged.
    pub fn repair(path: &Path, manager: Version) -> Result<Self> {
        let store = Self::lock(path, manager)?;
        store.tidy()?;
        let link = match current(&store.root) {
            Err(e) if !e.is_damage() => return Err(e),
            other => other,
        };
        let active = match &link {
            Ok(Some(id)) => match load(&store.root, id, manager) {
                Ok(release) => Some((id, Some(release.oldest_rollback))),
                // It is for a later version of the package, not damaged.
                Err(StoreError::Document { .. }) => Some((id, None)),
                Err(StoreError::NotInstalled(_)) => None,
                Err(e) if e.is_damage() => None,
                Err(e) => return Err(e),
            },
            _ => None,
        };
        let mut now = match store.read_state() {
            Ok(Some(state)) => match (state.pending, &link) {
                (Some(pending), Ok(id)) if id.as_ref() == Some(&pending.release) => pending.then,
                // Nobody knows whether it became active.
                (Some(pending), Err(_)) => Record {
                    floor: state.now.floor.max(pending.then.floor),
                    ..Record::default()
                },
                _ => state.now,
            },
            Ok(None) => store.rebuild(&link)?,
            Err(e) if e.is_damage() => store.rebuild(&link)?,
            Err(e) => return Err(e),
        };
        now.floor = now.floor.max(active.and_then(|(_, floor)| floor));
        match &active {
            None => now.chosen.clear(),
            // Someone took a record or a link from elsewhere.
            Some((id, _)) => {
                if let Ok(document) = store.document(id)
                    && let installed = store.names_in(id)?
                    && !is_complete(&document, &now.chosen, &installed)
                {
                    now.chosen = installed;
                }
            }
        }
        if let Some(previous) = &now.previous
            && (active.is_none() || load(&store.root, &previous.release, manager).is_err())
        {
            now.previous = None;
        }
        // Without an active release only the floor protects the data, so it comes first.
        store.write_state(&State::new(now, None))?;
        if active.is_none() {
            store.root.remove(CURRENT)?;
            store.root.sync()?;
        }
        Ok(store)
    }

    fn rebuild(&self, link: &Result<Option<ReleaseId>>) -> Result<Record> {
        let text = self.root.read_what_is_left(STATE, MAX_STATE_SIZE);
        let mut floor = legible_floor(&text);
        // The one that `current` leads to was active, even if it is gone.
        let named = link.iter().flatten().cloned();
        for id in self.releases()?.into_iter().chain(named) {
            floor = floor.max(Some(match load(&self.root, &id, self.manager) {
                Ok(release) => release.oldest_rollback,
                // No release asks for more than its own version.
                Err(_) => id.version(),
            }));
        }
        let active = link.as_ref().ok().and_then(Option::as_ref);
        Ok(Record {
            // If it cannot be read, no release stays active.
            chosen: active
                .and_then(|id| self.names_in(id).ok())
                .unwrap_or_default(),
            previous: None,
            floor,
        })
    }

    fn names_in(&self, id: &ReleaseId) -> Result<BTreeSet<String>> {
        let components = selected(&release_dir(&self.root, id)?)?;
        Ok(components.into_keys().collect())
    }

    /// The active release, without opening the store for changes, to start the Agent while another process may be
    /// updating it. See [`Installed::needs_manager`].
    pub fn read_active(path: &Path, manager: Version) -> Result<Option<Installed>> {
        let root = open_root(path)?;
        loop {
            let Some(id) = current(&root)? else {
                return Ok(None);
            };
            sys::meanwhile();
            match load(&root, &id, manager) {
                // Two updates in the meantime may have removed it.
                Err(_) if current(&root)?.as_ref() != Some(&id) => {}
                Err(StoreError::NotInstalled(_)) => return Err(dangling(&root, &id)),
                other => {
                    let release = other?;
                    // Once it runs, it may change the data. If a loss of power then undid the switch, its floor would
                    // be forgotten.
                    match root.sync() {
                        // A file system that cannot be written has nothing to flush.
                        Err(e) if e.is(Errno::ROFS) || e.is(Errno::INVAL) => {}
                        other => other?,
                    }
                    return Ok(Some(release));
                }
            }
        }
    }

    pub fn active(&self) -> Result<Option<Installed>> {
        current(&self.root)?
            .map(|id| load(&self.root, &id, self.manager))
            .transpose()
    }

    /// The names that were chosen when an installed release was activated, without what came along because others need it
    /// or because it is always there. This is known of the active release and of the rollback target. Of any other, all
    /// installed components count as chosen.
    pub fn chosen(&self, id: &ReleaseId) -> Result<BTreeSet<String>> {
        let now = self.recover()?;
        if current(&self.root)?.as_ref() == Some(id) {
            return Ok(now.chosen);
        }
        match now.previous {
            Some(previous) if previous.release == *id => Ok(previous.chosen),
            _ => self.names_in(id),
        }
    }

    /// The release that was active before this one, if this system may return to it. It has the components that were
    /// chosen then: activate it with its own [`Store::chosen`].
    pub fn rollback_target(&self) -> Result<Option<Installed>> {
        let now = self.recover()?;
        let (Some(previous), Some(active)) = (now.previous, self.active()?) else {
            return Ok(None);
        };
        let previous = previous.release;
        let target = load(&self.root, &previous, self.manager)?;
        // After a rollback, the previous release is the newer one.
        if target.build >= active.build {
            return Ok(None);
        }
        let document = self.document(&previous)?;
        let wanted = Wanted {
            channel: document.channel,
            rollback: Some(document.version),
        };
        let admitted = admit(&document, wanted, Some(active.build), now.floor);
        Ok(admitted.is_ok().then_some(target))
    }

    /// Compares the files of an installed release with those that were installed. Reads all of them, so it takes a few
    /// seconds.
    pub fn verify(&self, id: &ReleaseId) -> Result<Vec<FileChange>> {
        let dir = release_dir(&self.root, id)?;
        changes(&dir)
    }

    /// The document of an installed release, if this manager can honour all of it.
    fn document(&self, id: &ReleaseId) -> Result<Document> {
        let dir = release_dir(&self.root, id)?;
        let data = read_in_release(&dir, DOCUMENT, document::MAX_SIZE)?;
        Document::parse(&data, self.manager).map_err(|e| document_error(dir.join(DOCUMENT), e))
    }

    /// An installed release as it was signed, to change its components without fetching the document again. It counts as
    /// verified, also when the signature has expired since: see "Changes from outside" in the documentation of this module.
    ///
    /// An older manager may not know all that the document asks for. That is an error here, while [`Store::active`] still
    /// starts the release.
    pub fn release(&self, id: &ReleaseId) -> Result<Release> {
        let dir = release_dir(&self.root, id)?;
        let signed = SignedDocument {
            document: read_in_release(&dir, DOCUMENT, document::MAX_SIZE)?,
            signature: read_in_release(&dir, SIGNATURE, MAX_SIGNATURE_SIZE)?,
        };
        Release::installed(signed, self.manager).map_err(|e| document_error(dir.join(DOCUMENT), e))
    }

    pub fn releases(&self) -> Result<BTreeSet<ReleaseId>> {
        Ok(self
            .releases
            .entries()?
            .iter()
            .filter_map(|name| name.to_str()?.parse().ok())
            .collect())
    }

    /// Whether a release may become the active one. To ask before a long download.
    pub fn check(&self, release: &Release, wanted: Wanted) -> Result<()> {
        let digest = Digest::of(&release.signed.document);
        self.admit(release.document(), digest, wanted)?;
        Ok(())
    }

    /// Returns the active release and the record it was admitted with.
    fn admit(
        &self,
        candidate: &Document,
        digest: Digest,
        wanted: Wanted,
    ) -> Result<(Option<Installed>, Record)> {
        let now = self.recover()?;
        let active = self.active()?;
        // Another choice of components of the active release is not an update.
        if active.as_ref().is_some_and(|a| a.digest == digest) {
            wanted.check_version(candidate.version)?;
        } else {
            admit(
                candidate,
                wanted,
                active.as_ref().map(|a| a.build),
                now.floor,
            )?;
        }
        Ok((active, now))
    }

    /// Puts a release on disk next to the active one. An archive that the store already has is not read from the layout,
    /// unless its files were changed. After an error, a second attempt continues with the archives that were complete.
    ///
    /// A release that is there already is replaced if it is damaged or changed. The active one is left as it is, because
    /// for a moment nothing would be where `current` leads.
    pub fn install(
        &mut self,
        release: &Release,
        selection: &Selection,
        layout: &Layout,
    ) -> Result<ReleaseId> {
        if selection.document != Digest::of(&release.signed.document) {
            return Err(StoreError::OtherRelease);
        }
        self.recover()?;
        let id = ReleaseId::new(release, selection);
        let installed = load(&self.root, &id, self.manager);
        if current(&self.root)?.as_ref() == Some(&id) {
            return installed.map(|_| id);
        }
        match installed.and_then(|_| self.verify(&id)) {
            Ok(changes) if changes.is_empty() => return Ok(id),
            Ok(_) | Err(StoreError::NotInstalled(_)) => {}
            Err(e) if e.is_damage() => {}
            Err(e) => return Err(e),
        }
        let result = self.make(&id, release, selection, layout);
        if result.is_err() {
            // The disk may be full. If this fails too, the next change tries again.
            let _ = self.staging.clear();
        }
        result.map(|()| id)
    }

    /// Installs the active release again, because its files were changed. The new ones take the place of the old ones in
    /// one step, which some file systems cannot do. Programs that run keep the files that they have open.
    pub fn restore(
        &mut self,
        release: &Release,
        selection: &Selection,
        layout: &Layout,
    ) -> Result<()> {
        self.recover()?;
        let id = ReleaseId::new(release, selection);
        if current(&self.root)?.as_ref() != Some(&id) {
            return Err(StoreError::OtherChoice(id));
        }
        let result = self.make(&id, release, selection, layout);
        if result.is_err() {
            let _ = self.staging.clear();
        }
        result
    }

    /// The archives that [`Store::install`] and [`Store::restore`] will read from the layout, if there is room for what
    /// is in them. To ask before a download: `size` tells how much of an archive will still be added to the same file
    /// system.
    pub fn missing<'a>(
        &self,
        selection: &'a Selection,
        size: impl Fn(&Artifact) -> u64,
    ) -> Result<Vec<(&'a String, &'a Artifact)>> {
        self.discard_leftovers(selection);
        let missing: Vec<_> = selection
            .components()
            .iter()
            .filter(|(_, artifact)| !self.is_reusable(&artifact.digest))
            .collect();
        let mut needed = space_for(
            missing.iter().map(|(_, artifact)| *artifact),
            selection.components().values(),
        );
        needed.bytes += missing.iter().map(|(_, a)| size(a)).sum::<u64>();
        has_space(self.root.path(), needed, self.root.free_space()?)?;
        Ok(missing)
    }

    fn make(
        &self,
        id: &ReleaseId,
        release: &Release,
        selection: &Selection,
        layout: &Layout,
    ) -> Result<()> {
        let missing = self.missing(selection, |_| 0)?;

        let mut done = BTreeSet::new();
        for (name, artifact) in missing {
            // Two components may have the same archive.
            if !done.insert(artifact.digest) {
                continue;
            }
            let blob = layout
                .blob(&artifact.digest)
                .map_err(|source| StoreError::Layout {
                    component: name.clone(),
                    source,
                })?;
            let hex = artifact.digest.hex();
            let dir = self.staging.make_dir(&hex, DIR_MODE)?;
            let tree = dir.make_dir(TREE, DIR_MODE)?;
            let mut unpacked = Ok(());
            dir.write_file(FILES, FILE_MODE, |file| {
                let mut list = BufWriter::new(file);
                unpacked = unpack(blob, artifact, &tree, &mut list);
                list.flush()
            })?;
            unpacked.map_err(|source| StoreError::Unpack {
                component: name.clone(),
                source,
            })?;
            self.publish(&hex, &self.components)?;
        }

        let dir = self.staging.make_dir(id.as_str(), DIR_MODE)?;
        let tree = dir.make_dir(TREE, DIR_MODE)?;
        let mut lists = Vec::new();
        for (name, artifact) in selection.components() {
            let from = self.components.dir(artifact.digest.hex())?;
            merge(&from.dir(TREE)?, &tree, Path::new("")).map_err(|e| match e {
                MergeError::Io(e) => e.into(),
                MergeError::Conflict(path) => StoreError::Conflict {
                    component: name.clone(),
                    path,
                },
            })?;
            lists.extend(read(&from, FILES, files::MAX_SIZE)?);
        }
        let digests = selection.components().iter();
        let selected: BTreeMap<_, _> = digests.map(|(name, a)| (name, a.digest)).collect();
        dir.write_file(DOCUMENT, FILE_MODE, sys::all(&release.signed.document))?;
        dir.write_file(SIGNATURE, FILE_MODE, sys::all(&release.signed.signature))?;
        dir.write_file(SELECTED, FILE_MODE, sys::all(&json(&selected)))?;
        dir.write_file(FILES, FILE_MODE, sys::all(&lists))?;
        if current(&self.root)?.as_ref() == Some(id) {
            return self.swap(id);
        }
        self.publish(id.as_str(), &self.releases)
    }

    /// Removes the archives of installations that failed and were not tried again, so that they do not fill the disk.
    /// Only tries to: it is not what was asked for, and the space may be enough without it.
    fn discard_leftovers(&self, selection: &Selection) {
        let Ok(mut needed) = self.releases().and_then(|ids| self.archives_of(&ids)) else {
            return;
        };
        needed.extend(selection.components().values().map(|a| a.digest));
        let _ = self.discard_archives(&needed);
    }

    /// Whether an archive is there and unchanged. If it cannot be read, a new copy is what is needed.
    fn is_reusable(&self, archive: &Digest) -> bool {
        let dir = self.components.dir(archive.hex());
        dir.map_err(StoreError::from)
            .and_then(|dir| changes(&dir))
            .is_ok_and(|changes| changes.is_empty())
    }

    /// Moves a complete directory out of staging, once all of it is on disk. Releases that were made from an archive
    /// keep its files when it is replaced.
    fn publish(&self, name: &str, to: &Dir) -> Result<()> {
        self.staging.dir(name)?.sync_tree()?;
        let old = format!("{name}.old");
        if to.kind(name)?.is_some() {
            self.take_out(to, name, &old)?;
        }
        self.staging.rename(name, to, name)?;
        to.sync()?;
        self.staging.remove(&old)?;
        Ok(())
    }

    /// Like publish(), for the active release: there is always one where `current` leads.
    fn swap(&self, id: &ReleaseId) -> Result<()> {
        self.staging.dir(id.as_str())?.sync_tree()?;
        self.staging.exchange(id.as_str(), &self.releases)?;
        self.releases.sync()?;
        self.staging.remove(id.as_str())?;
        Ok(())
    }

    /// Makes an installed release the active one, and records the choice it was installed for. Restarting the Agent is up
    /// to the caller. For the active release only the choice changes, and nothing has to restart.
    ///
    /// After an error, [`Store::active`] and [`Store::chosen`] tell what is true: the last step may have failed after the
    /// change.
    pub fn activate(
        &mut self,
        id: &ReleaseId,
        chosen: &BTreeSet<String>,
        wanted: Wanted,
    ) -> Result<()> {
        let candidate = load(&self.root, id, self.manager)?;
        let document = self.document(id)?;
        let (active, now) = self.admit(&document, candidate.digest, wanted)?;
        // Otherwise a later release would lose what is installed, or bring what is not.
        if !is_complete(&document, chosen, candidate.components.keys()) {
            return Err(StoreError::OtherChoice(id.clone()));
        }
        let chosen = chosen.clone();
        let previous = match active {
            Some(active) if active.id == *id => {
                if chosen != now.chosen {
                    self.write_state(&State::new(Record { chosen, ..now }, None))?;
                }
                return Ok(());
            }
            // Adding a component must not cost the way back to the release before.
            Some(active) if active.digest == candidate.digest => now.previous.clone(),
            Some(active) => Some(Previous {
                release: active.id,
                chosen: now.chosen.clone(),
            }),
            None => None,
        };
        let then = Record {
            chosen,
            previous,
            floor: now.floor.max(Some(candidate.oldest_rollback)),
        };

        // If the disk is full, this fails and nothing was changed: remove old releases first.
        let pending = Pending {
            release: id.clone(),
            then: then.clone(),
        };
        self.write_state(&State::new(now, Some(pending)))?;
        self.root.symlink(target(id).as_os_str(), NEW_CURRENT)?;
        // From here on the new release is the active one.
        self.root.rename(NEW_CURRENT, &self.root, CURRENT)?;
        self.root.sync()?;
        // The switch is complete, and what is on disk already tells of it, so failing would mislead.
        let _ = self.write_state(&State::new(then, None));
        Ok(())
    }

    /// Removes the releases that are neither active, nor the rollback target, nor in use, and the archives only they
    /// needed.
    pub fn prune(&mut self, in_use: &[ReleaseId]) -> Result<()> {
        let now = self.recover()?;
        let mut keep: BTreeSet<ReleaseId> = in_use.iter().cloned().collect();
        keep.extend(current(&self.root)?);
        keep.extend(now.previous.map(|p| p.release));
        let (keep, remove): (BTreeSet<_>, BTreeSet<_>) = self
            .releases()?
            .into_iter()
            .partition(|id| keep.contains(id));

        // Read first: if this fails, nothing is removed.
        let needed = self.archives_of(&keep)?;
        for id in &remove {
            self.discard(&self.releases, id.as_str())?;
        }
        self.discard_archives(&needed)
    }

    fn archives_of(&self, releases: &BTreeSet<ReleaseId>) -> Result<BTreeSet<Digest>> {
        let mut archives = BTreeSet::new();
        for id in releases {
            archives.extend(selected(&self.releases.dir(id.as_str())?)?.into_values());
        }
        Ok(archives)
    }

    fn discard_archives(&self, needed: &BTreeSet<Digest>) -> Result<()> {
        for name in self.components.entries()? {
            if let Some(hex) = name.to_str()
                && Digest::from_hex(hex).is_some_and(|digest| !needed.contains(&digest))
            {
                self.discard(&self.components, hex)?;
            }
        }
        Ok(())
    }

    /// Deletes a directory such that no part of it is ever left in its place.
    fn discard(&self, from: &Dir, name: &str) -> Result<()> {
        self.take_out(from, name, name)?;
        from.sync()?;
        self.staging.remove(name)?;
        Ok(())
    }

    fn take_out(&self, from: &Dir, name: &str, new: &str) -> Result<()> {
        from.rename(name, &self.staging, new).map_err(|e| {
            if e.is(Errno::XDEV) {
                StoreError::NotOnVolume(from.join(name))
            } else {
                e.into()
            }
        })
    }

    /// Removes what an interrupted change left behind.
    fn tidy(&self) -> Result<()> {
        // Another process may have died before it flushed its moves. Without this, a loss of power could bring back a
        // directory whose files are deleted next, or take away something that a later step relies on.
        self.root.sync()?;
        self.releases.sync()?;
        self.components.sync()?;
        self.staging.clear()?;
        self.root.remove(NEW_CURRENT)?;
        self.root.remove(NEW_STATE)?;
        Ok(())
    }

    /// Completes or undoes a change that was interrupted. Returns what is true now.
    fn recover(&self) -> Result<Record> {
        self.tidy()?;
        let active = current(&self.root)?;
        if let Some(id) = &active
            && self.releases.kind(id.as_str())? != Some(Kind::Dir)
        {
            return Err(dangling(&self.root, id));
        }
        let Some(state) = self.read_state()? else {
            // An active release would be among them.
            if !self.releases.entries()?.is_empty() || !self.components.entries()?.is_empty() {
                // Without the floor, a rollback could make the Agent destroy its data.
                return Err(damaged(self.root.join(STATE), "it is missing"));
            }
            self.write_state(&State::new(Record::default(), None))?;
            return Ok(Record::default());
        };
        let Some(pending) = state.pending else {
            return Ok(state.now);
        };
        let now = if active.as_ref() == Some(&pending.release) {
            pending.then
        } else {
            state.now
        };
        // On a full disk this fails. What is there says the same, and nothing could free space if this were an error.
        let _ = self.write_state(&State::new(now.clone(), None));
        Ok(now)
    }

    fn read_state(&self) -> Result<Option<State>> {
        if self.root.kind(STATE)?.is_none() {
            return Ok(None);
        }
        let data = read(&self.root, STATE, MAX_STATE_SIZE)?;
        let path = self.root.join(STATE);
        let format = serde_json::from_slice::<serde_json::Value>(&data)
            .ok()
            .and_then(|state| state["format"].as_u64());
        if format.is_some_and(|f| f > STATE_FORMAT) {
            return Err(StoreError::TooNew(path));
        }
        serde_json::from_slice(&data)
            .map(Some)
            .map_err(|e| damaged(path, e))
    }

    fn write_state(&self, state: &State) -> Result<()> {
        let data = json(state);
        self.root
            .write_file(NEW_STATE, FILE_MODE, sys::all(&data))?;
        self.root.sync_file(NEW_STATE)?;
        self.root.rename(NEW_STATE, &self.root, STATE)?;
        self.root.sync()?;
        Ok(())
    }
}

/// Whether the installed components are those that were chosen and what these need.
fn is_complete<'a>(
    document: &Document,
    chosen: &BTreeSet<String>,
    installed: impl IntoIterator<Item = &'a String>,
) -> bool {
    complete(document, chosen).is_ok_and(|names| names.into_keys().eq(installed))
}

fn open_root(path: &Path) -> Result<Dir> {
    let root = Dir::open(path)?;
    if !root.is_private()? {
        return Err(StoreError::NotPrivate(path.to_owned()));
    }
    Ok(root)
}

fn damaged(path: PathBuf, reason: impl ToString) -> StoreError {
    StoreError::Damaged {
        path,
        reason: reason.to_string(),
    }
}

fn damaged_release(path: PathBuf, reason: impl ToString) -> StoreError {
    StoreError::DamagedRelease {
        path,
        reason: reason.to_string(),
    }
}

/// Reads a small file that must be there.
fn read(dir: &Dir, name: &str, most: u64) -> Result<Vec<u8>> {
    match dir.read_file(name, most) {
        Ok(Some(data)) => Ok(data),
        Ok(None) => Err(damaged(dir.join(name), "it is missing")),
        // Not a file, too large, or on a bad block. Other errors may pass.
        Err(e)
            if [Errno::INVAL, Errno::FBIG, Errno::IO]
                .iter()
                .any(|n| e.is(*n)) =>
        {
            Err(damaged(e.path, e.source))
        }
        Err(e) => Err(e.into()),
    }
}

fn read_in_release(dir: &Dir, name: &str, most: u64) -> Result<Vec<u8>> {
    read(dir, name, most).map_err(|e| match e {
        StoreError::Damaged { path, reason } => StoreError::DamagedRelease { path, reason },
        other => other,
    })
}

/// The highest floor in what is left of a record. It may end early, or be damaged elsewhere.
fn legible_floor(text: &[u8]) -> Option<Version> {
    let text = String::from_utf8_lossy(text);
    let values = text.split("\"floor\"").skip(1);
    values
        .filter_map(|rest| {
            let rest = rest.trim_start().strip_prefix(':')?.trim_start();
            rest.strip_prefix('"')?.split_once('"')?.0.parse().ok()
        })
        .max()
}

fn dangling(root: &Dir, id: &ReleaseId) -> StoreError {
    damaged(root.join(CURRENT), format!("release {id} is not there"))
}

fn json(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec_pretty(value).expect("maps with text keys can always be written")
}

/// Where `current` leads for a release.
fn target(id: &ReleaseId) -> PathBuf {
    [RELEASES, id.as_str(), TREE].iter().collect()
}

fn current(root: &Dir) -> Result<Option<ReleaseId>> {
    if root.kind(CURRENT)?.is_none() {
        return Ok(None);
    }
    let link = root.read_link(CURRENT)?;
    let id = Path::new(&link)
        .iter()
        .nth(1)
        .and_then(|id| id.to_str()?.parse::<ReleaseId>().ok())
        .filter(|id| target(id).as_os_str().as_bytes() == link.as_bytes());
    match id {
        Some(id) => Ok(Some(id)),
        None => Err(damaged(
            root.join(CURRENT),
            format!("it leads to {link:?}, which is not a release"),
        )),
    }
}

fn release_dir(root: &Dir, id: &ReleaseId) -> Result<Dir> {
    root.dir(RELEASES)?.dir(id.as_str()).map_err(|e| {
        if e.is(Errno::NOENT) || e.is(Errno::NOTDIR) {
            StoreError::NotInstalled(id.clone())
        } else {
            e.into()
        }
    })
}

/// What a document says was valid when it was installed. If it is not any more, the file was damaged, unless a later
/// version of this code wrote it.
fn document_error(path: PathBuf, source: DocumentError) -> StoreError {
    match source {
        DocumentError::UnknownFormat { .. } | DocumentError::ManagerTooOld { .. } => {
            StoreError::Document { path, source }
        }
        other => damaged_release(path, other),
    }
}

/// Reads an installed release, even if its document asks for a later version of this code.
fn load(root: &Dir, id: &ReleaseId, manager: Version) -> Result<Installed> {
    let dir = release_dir(root, id)?;
    let data = read_in_release(&dir, DOCUMENT, document::MAX_SIZE)?;
    let document = Essentials::parse(&data).map_err(|e| document_error(dir.join(DOCUMENT), e))?;
    if dir.kind(TREE)? != Some(Kind::Dir) {
        return Err(damaged_release(dir.join(TREE), "it is missing"));
    }
    Ok(Installed {
        id: id.clone(),
        build: Build {
            version: document.version,
            created: document.created,
        },
        oldest_rollback: document.oldest_rollback,
        policy: document.policy,
        needs_manager: Some(document.minimum_manager).filter(|v| document::needs_newer(v, manager)),
        components: selected(&dir)?,
        tree: dir.join(TREE),
        digest: Digest::of(&data),
        origins: document.components,
    })
}

fn selected(release: &Dir) -> Result<BTreeMap<String, Digest>> {
    let data = read_in_release(release, SELECTED, MAX_STATE_SIZE)?;
    serde_json::from_slice(&data).map_err(|e| damaged_release(release.join(SELECTED), e))
}

/// Compares the tree in a directory with the list next to it.
fn changes(dir: &Dir) -> Result<Vec<FileChange>> {
    let path = dir.join(FILES);
    let list = String::from_utf8(read_in_release(dir, FILES, files::MAX_SIZE)?)
        .map_err(|e| damaged_release(path.clone(), e))?;
    let list: Files = list.parse().map_err(|e: String| damaged_release(path, e))?;
    Ok(list.changes(&dir.dir(TREE)?)?)
}

pub(crate) enum MergeError {
    Io(IoError),
    Conflict(PathBuf),
}

impl From<IoError> for MergeError {
    fn from(e: IoError) -> Self {
        MergeError::Io(e)
    }
}

/// Gives the files and links of a component a second name in the tree of a release. Only directories may be there
/// already.
pub(crate) fn merge(from: &Dir, to: &Dir, at: &Path) -> std::result::Result<(), MergeError> {
    for name in from.entries()? {
        let name: &OsStr = &name;
        let conflict = || MergeError::Conflict(at.join(name));
        if from.kind(name)? == Some(Kind::Dir) {
            let next = match to.kind(name)? {
                None => to.make_dir(name, DIR_MODE)?,
                Some(Kind::Dir) => to.dir(name)?,
                Some(_) => return Err(conflict()),
            };
            merge(&from.dir(name)?, &next, &at.join(name))?;
        } else {
            from.link(name, to).map_err(|e| {
                if e.is(Errno::EXIST) {
                    conflict()
                } else {
                    e.into()
                }
            })?;
        }
    }
    Ok(())
}

/// The most that unpacking the missing archives and merging all of them can take. The limits of a document cannot
/// overflow this.
fn space_for<'a>(
    missing: impl Iterator<Item = &'a Artifact>,
    all: impl Iterator<Item = &'a Artifact>,
) -> Space {
    let mut needed = RESERVE;
    for artifact in missing {
        needed.bytes += artifact.unpacked_size + artifact.entries * ENTRY_SPACE;
        needed.files += artifact.entries;
    }
    // Hard links take no inodes, and directories are few.
    needed.bytes += all.map(|a| a.entries * ENTRY_SPACE).sum::<u64>();
    needed
}

fn has_space(path: &Path, needed: Space, free: Space) -> Result<()> {
    let path = path.to_owned();
    if needed.bytes > free.bytes {
        return Err(StoreError::NoSpace {
            path,
            needed: needed.bytes,
            free: free.bytes,
        });
    }
    if needed.files > free.files {
        return Err(StoreError::NoInodes {
            path,
            needed: needed.files,
            free: free.files,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
