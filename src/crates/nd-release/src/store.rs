// SPDX-License-Identifier: GPL-3.0-or-later

//! The releases on disk, and which one is active.
//!
//! ```text
//! lock                          held by the one process that may change the store
//! state.json                    the rollback target, the rollback floor, and a change in progress
//! current -> releases/ID/tree   the active release
//! releases/ID/release.json      the signed document, and release.sig, its signature
//! releases/ID/components.json   the components chosen from it
//! releases/ID/tree/             all of them merged, as hard links to:
//! components/HEX/               one unpacked archive, named by its digest
//! staging/                      work in progress, deleted whenever a change begins
//! ```
//!
//! Releases with the same archive share its files. Programs start from `tree` of a release and not through `current`,
//! so an update never mixes versions.
//!
//! # Invariants
//!
//! They hold after a crash or a loss of power at any point:
//!
//! 1. What is in `components` and `releases` is complete, came from a verified release, and is on disk. Everything is
//!    made in `staging`, flushed, and moved in one step. It is moved back in one step before it is deleted.
//! 2. `current` is absent or leads to a release in `releases`. It is replaced in one step, and nothing else decides
//!    which release is active.
//! 3. The floor is at least the `oldest_rollback` of every release that was ever active, and the active release is not
//!    below it. The floor is raised before a release can run, because it may change the data on disk as soon as it
//!    does.
//! 4. The rollback target, if there is one, is in `releases`.
//! 5. One process changes the store at a time.
//!
//! Invariants 3 and 4 involve two files, `current` and `state.json`, which cannot change together. So `state.json`
//! first records which release is to become active and what will be true then. Whether it did is read from `current`,
//! when the store is opened and at the start of every change.
//!
//! Only root can write to the store, so what is in it is not verified again. A signature that has expired since does
//! not keep an installed release from running.

use crate::digest::Digest;
use crate::document::{Artifact, Document, DocumentError};
use crate::layout::{Layout, LayoutError};
use crate::release::{Release, ReleaseId, Selection};
use crate::sys::{self, DIR_MODE, Dir, IoError, Kind, Space};
use crate::unpack::{UnpackError, unpack};
use crate::version::{Refused, Version, Wanted, admit};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{DirBuilder, File};
use std::io::{self, Write};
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
    #[error("{} is damaged: {reason}", .path.display())]
    Damaged { path: PathBuf, reason: String },
    #[error(transparent)]
    Io(#[from] IoError),
}

type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    /// The release to return to.
    previous: Option<ReleaseId>,
    floor: Option<Version>,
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

/// A release in the store.
#[derive(Clone, Debug)]
pub struct Installed {
    pub id: ReleaseId,
    pub document: Document,
    pub components: BTreeMap<String, Artifact>,
    /// The directory with the files of all components. It does not change while the release is installed.
    pub tree: PathBuf,
    digest: Digest,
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
        let store = Store {
            releases: root.open_or_make_dir(RELEASES, DIR_MODE)?,
            components: root.open_or_make_dir(COMPONENTS, DIR_MODE)?,
            // Not even its names are for others until they are complete.
            staging: root.open_or_make_dir(STAGING, 0o700)?,
            root,
            manager,
            _lock: lock,
        };
        store.recover()?;
        Ok(store)
    }

    /// The active release, without opening the store for changes, to start the Agent while another process may be
    /// updating it.
    pub fn read_active(path: &Path, manager: Version) -> Result<Option<Installed>> {
        let root = open_root(path)?;
        loop {
            let Some(id) = current(&root)? else {
                return Ok(None);
            };
            match load(&root, &id, manager) {
                // Two updates in the meantime may have removed it.
                Err(_) if current(&root)?.as_ref() != Some(&id) => {}
                Err(StoreError::NotInstalled(_)) => return Err(dangling(&root, &id)),
                other => return other.map(Some),
            }
        }
    }

    pub fn active(&self) -> Result<Option<Installed>> {
        current(&self.root)?
            .map(|id| load(&self.root, &id, self.manager))
            .transpose()
    }

    /// The release that was active before this one, if this system may return to it.
    pub fn rollback_target(&self) -> Result<Option<Installed>> {
        let now = self.recover()?;
        let (Some(previous), Some(active)) = (now.previous, self.active()?) else {
            return Ok(None);
        };
        let target = load(&self.root, &previous, self.manager)?;
        let wanted = Wanted {
            channel: target.document.channel,
            rollback: false,
        };
        // Only a request for a rollback may be in the way. After a rollback, the previous release is the newer one.
        let admitted = admit(&target.document, wanted, Some(&active.document), now.floor);
        Ok(matches!(admitted, Err(Refused::Older { .. })).then_some(target))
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
        if active.as_ref().is_none_or(|a| a.digest != digest) {
            admit(
                candidate,
                wanted,
                active.as_ref().map(|a| &a.document),
                now.floor,
            )?;
        }
        Ok((active, now))
    }

    /// Puts a release on disk next to the active one. Archives that the store already has are not read again. After an
    /// error, a second attempt continues with the archives that were complete.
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
        if self.releases.kind(id.as_str())?.is_some() {
            return Ok(id);
        }
        let result = self.make(&id, release, selection, layout);
        if result.is_err() {
            // The disk may be full. If this fails too, the next change tries again.
            let _ = self.staging.clear();
        }
        result.map(|()| id)
    }

    fn make(
        &self,
        id: &ReleaseId,
        release: &Release,
        selection: &Selection,
        layout: &Layout,
    ) -> Result<()> {
        let mut missing = Vec::new();
        for (name, artifact) in selection.components() {
            if self.components.kind(artifact.digest.hex())?.is_none() {
                missing.push((name, artifact));
            }
        }
        let needed = space_for(
            missing.iter().map(|(_, artifact)| *artifact),
            selection.components().values(),
        );
        has_space(self.root.path(), needed, self.root.free_space()?)?;

        for (name, artifact) in missing {
            let hex = artifact.digest.hex();
            // Two components may have the same archive.
            if self.components.kind(&hex)?.is_some() {
                continue;
            }
            let blob = layout
                .blob(&artifact.digest)
                .map_err(|source| StoreError::Layout {
                    component: name.clone(),
                    source,
                })?;
            let dir = self.staging.make_dir(&hex, DIR_MODE)?;
            unpack(blob, artifact, &dir).map_err(|source| StoreError::Unpack {
                component: name.clone(),
                source,
            })?;
            self.publish(&hex, &self.components)?;
        }

        let dir = self.staging.make_dir(id.as_str(), DIR_MODE)?;
        let tree = dir.make_dir(TREE, DIR_MODE)?;
        for (name, artifact) in selection.components() {
            let from = self.components.dir(artifact.digest.hex())?;
            merge(&from, &tree, Path::new("")).map_err(|e| match e {
                MergeError::Io(e) => e.into(),
                MergeError::Conflict(path) => StoreError::Conflict {
                    component: name.clone(),
                    path,
                },
            })?;
        }
        let selected = json(selection.components());
        dir.write_file(DOCUMENT, FILE_MODE, sys::all(&release.signed.document))?;
        dir.write_file(SIGNATURE, FILE_MODE, sys::all(&release.signed.signature))?;
        dir.write_file(SELECTED, FILE_MODE, sys::all(&selected))?;
        self.publish(id.as_str(), &self.releases)
    }

    /// Moves a complete directory out of staging, once all of it is on disk.
    fn publish(&self, name: &str, to: &Dir) -> Result<()> {
        self.staging.dir(name)?.sync_tree()?;
        self.staging.rename(name, to, name)?;
        to.sync()?;
        Ok(())
    }

    /// Makes an installed release the active one. Restarting the Agent is up to the caller.
    ///
    /// After an error, [`Store::active`] tells which release is active: the last step may have failed after the switch.
    pub fn activate(&mut self, id: &ReleaseId, wanted: Wanted) -> Result<()> {
        let candidate = load(&self.root, id, self.manager)?;
        let (active, now) = self.admit(&candidate.document, candidate.digest, wanted)?;
        let previous = match active {
            Some(active) if active.id == *id => return Ok(()),
            // Adding a component must not cost the way back to the release before.
            Some(active) if active.digest == candidate.digest => now.previous.clone(),
            Some(active) => Some(active.id),
            None => None,
        };
        let then = Record {
            previous,
            floor: now.floor.max(Some(candidate.document.oldest_rollback)),
        };

        self.write_state(&State {
            format: STATE_FORMAT,
            now,
            pending: Some(Pending {
                release: id.clone(),
                then: then.clone(),
            }),
        })?;
        self.root.symlink(target(id).as_os_str(), NEW_CURRENT)?;
        // From here on the new release is the active one.
        self.root.rename(NEW_CURRENT, &self.root, CURRENT)?;
        self.root.sync()?;
        // The switch is complete, so failing would mislead. The next change repeats this and reports the error.
        let _ = self.write_state(&State {
            format: STATE_FORMAT,
            now: then,
            pending: None,
        });
        Ok(())
    }

    /// Removes the releases that are neither active, nor the rollback target, nor in use, and the archives only they
    /// needed.
    pub fn prune(&mut self, in_use: &[ReleaseId]) -> Result<()> {
        let now = self.recover()?;
        let mut keep: BTreeSet<ReleaseId> = in_use.iter().cloned().collect();
        keep.extend(current(&self.root)?);
        keep.extend(now.previous);
        let (keep, remove): (Vec<_>, Vec<_>) = self
            .releases()?
            .into_iter()
            .partition(|id| keep.contains(id));

        // Read first: if this fails, nothing is removed.
        let mut needed = BTreeSet::new();
        for id in &keep {
            let components = selected(&self.releases.dir(id.as_str())?)?;
            needed.extend(components.values().map(|a| a.digest));
        }
        for id in &remove {
            self.discard(&self.releases, id.as_str())?;
        }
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
        from.rename(name, &self.staging, name)?;
        from.sync()?;
        self.staging.remove(name)?;
        Ok(())
    }

    /// Completes or undoes a change that was interrupted. Returns what is true now.
    fn recover(&self) -> Result<Record> {
        self.staging.clear()?;
        self.root.remove(NEW_CURRENT)?;
        self.root.remove(NEW_STATE)?;

        let active = current(&self.root)?;
        if let Some(id) = &active
            && self.releases.kind(id.as_str())? != Some(Kind::Dir)
        {
            return Err(dangling(&self.root, id));
        }
        let Some(state) = self.read_state()? else {
            if active.is_some() {
                // Without the floor, a rollback could make the Agent destroy its data.
                return Err(damaged(self.root.join(STATE), "it is missing"));
            }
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
        // The switch may not be on disk yet, and must be before the record that tells of it is gone.
        self.root.sync()?;
        self.write_state(&State {
            format: STATE_FORMAT,
            now: now.clone(),
            pending: None,
        })?;
        Ok(now)
    }

    fn read_state(&self) -> Result<Option<State>> {
        let Some(data) = self.root.read_file(STATE, MAX_STATE_SIZE)? else {
            return Ok(None);
        };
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
        self.root.write_file(NEW_STATE, FILE_MODE, |file| {
            file.write_all(&data)?;
            file.sync_all()
        })?;
        self.root.rename(NEW_STATE, &self.root, STATE)?;
        self.root.sync()?;
        Ok(())
    }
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

fn load(root: &Dir, id: &ReleaseId, manager: Version) -> Result<Installed> {
    let dir = root.dir(RELEASES)?.dir(id.as_str()).map_err(|e| {
        if e.is(Errno::NOENT) {
            StoreError::NotInstalled(id.clone())
        } else {
            e.into()
        }
    })?;
    let path = dir.join(DOCUMENT);
    let data = dir
        .read_file(DOCUMENT, crate::document::MAX_SIZE)?
        .ok_or_else(|| damaged(path.clone(), "it is missing"))?;
    Ok(Installed {
        id: id.clone(),
        document: Document::parse(&data, manager)
            .map_err(|source| StoreError::Document { path, source })?,
        components: selected(&dir)?,
        tree: dir.join(TREE),
        digest: Digest::of(&data),
    })
}

fn selected(release: &Dir) -> Result<BTreeMap<String, Artifact>> {
    let path = release.join(SELECTED);
    let data = release
        .read_file(SELECTED, MAX_STATE_SIZE)?
        .ok_or_else(|| damaged(path.clone(), "it is missing"))?;
    serde_json::from_slice(&data).map_err(|e| damaged(path, e))
}

enum MergeError {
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
fn merge(from: &Dir, to: &Dir, at: &Path) -> std::result::Result<(), MergeError> {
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
