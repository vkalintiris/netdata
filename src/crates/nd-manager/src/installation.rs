// SPDX-License-Identifier: GPL-3.0-or-later

//! The store together with the record of its changes, as the commands and the service use them.

use crate::files::{self, Places};
use crate::history::{Back, Changes, Failed};
use crate::package::Package;
use crate::policy::Policy;
use nd_release::{Installed, Release, ReleaseId, Store, StoreError, Wanted};
use std::io::Read;
use std::time::{Duration, Instant};

const TRY_AGAIN: Duration = Duration::from_millis(200);
/// More than the records of a return need, also with large blocks.
const RESERVE: u64 = 256 << 10;

pub struct Installation<'a> {
    pub package: &'a Package,
    pub places: Places,
}

/// What became of a return to the release before.
#[derive(Debug, PartialEq)]
pub enum Way {
    /// Another release is active now.
    Taken,
    /// Not now, for this reason.
    Later(String),
    Closed(String),
}

impl Installation<'_> {
    /// Opens the store for changes. Waits a little for another process that has it open.
    pub fn open(&self) -> Result<Store, StoreError> {
        self.when_free(|| Store::open(&self.places.store(), self.package.version))
    }

    pub fn when_free<T>(&self, open: impl Fn() -> Result<T, StoreError>) -> Result<T, StoreError> {
        let give_up_at = Instant::now() + self.package.timing.lock;
        loop {
            match open() {
                Err(StoreError::Locked) if Instant::now() < give_up_at => {
                    std::thread::sleep(TRY_AGAIN);
                }
                other => return other,
            }
        }
    }

    /// The active release, for whoever only starts it or shows it.
    pub fn active(&self) -> Result<Option<Installed>, String> {
        let store = self.places.store();
        if !store.exists() {
            return Ok(None);
        }
        Store::read_active(&store, self.package.version).map_err(|e| e.to_string())
    }

    pub fn changes(&self) -> Result<Changes, String> {
        files::load(&self.places.changes())
    }

    /// Only for whoever has the store open.
    pub fn save(&self, _: &Store, changes: &Changes) -> Result<(), String> {
        files::save(&self.places.changes(), changes)
    }

    /// Makes sure that a return is possible later when the disk is full. Without room for that there is nothing to do.
    pub fn keep_reserve(&self) {
        let path = self.places.reserve();
        if std::fs::metadata(&path).is_ok_and(|m| m.len() == RESERVE) {
            return;
        }
        // Some file systems store zeros without using any room.
        let random = std::fs::File::open("/dev/urandom").and_then(|file| {
            let mut data = Vec::new();
            file.take(RESERVE).read_to_end(&mut data).map(|_| data)
        });
        let _ = random.and_then(|data| files::write(&path, &data));
    }

    /// Makes the release before the active one, after `from` failed. If the process dies on the way, `from` is still
    /// active, and its history says the same as now.
    pub fn go_back(&self, from: &Installed, change: u64, back: &Back, reason: &str) -> Way {
        self.try_to_go_back(from, change, back, reason)
            .unwrap_or_else(|e| match e {
                StoreError::Refused(_)
                | StoreError::NotInstalled(_)
                | StoreError::OtherChoice(_)
                | StoreError::Document { .. }
                | StoreError::Damaged { .. }
                | StoreError::DamagedRelease { .. } => Way::Closed(e.to_string()),
                other => Way::Later(other.to_string()),
            })
    }

    fn try_to_go_back(
        &self,
        from: &Installed,
        change: u64,
        back: &Back,
        reason: &str,
    ) -> Result<Way, StoreError> {
        let mut store = self.open()?;
        if store.active()?.is_none_or(|active| active.id != from.id) {
            // An administrator was faster.
            return Ok(Way::Taken);
        }
        let release = store.release(&back.release)?;
        let version = back.release.version();
        let wanted = Wanted {
            channel: version.channel(),
            rollback: Some(version),
        };
        store.check(&release, wanted)?;
        if let Err(e) = Policy::from_json(release.document().policy.get()) {
            return Ok(Way::Closed(format!("the policy of {version}: {e}")));
        }

        // The records need little, and it is made again later.
        let _ = std::fs::remove_file(self.places.reserve());
        let mut changes = self.changes().unwrap_or_default();
        // Another choice of components of the same release is no reason to leave out its version.
        if release.document().build() < from.build {
            changes.failed(from.build, reason.to_owned());
        }
        let failed = Failed {
            change,
            release: from.id.clone(),
            reason: reason.to_owned(),
        };
        changes.add(Some(&from.id), back.release.clone(), None, Some(failed));
        if let Err(e) = self.save(&store, &changes) {
            return Ok(Way::Later(e));
        }
        store.activate(&back.release, &back.chosen, wanted)?;
        Ok(Way::Taken)
    }

    /// Whether the policy of a release can be used here, and the one that came with its files is the same. Programs get
    /// what the signed one says.
    pub fn check_policy(
        &self,
        release: &Release,
        installed: Option<&ReleaseId>,
    ) -> Result<(), String> {
        let version = release.document().version;
        let signed = release.document().policy.get();
        Policy::from_json(signed).map_err(|e| {
            format!("this nd-manager cannot use the policy of release {version} ({e}): update the 'netdata' package with the system's package manager, then try again")
        })?;
        let Some(id) = installed else {
            return Ok(());
        };
        let tree = self.places.store().join("releases").join(id.as_str());
        let file = tree.join("tree").join(crate::setup::POLICY_FILE);
        let text = files::read(&file)?.unwrap_or_default();
        let value = |text: &[u8]| serde_json::from_slice::<serde_json::Value>(text).ok();
        if value(&text) != value(signed.as_bytes()) {
            return Err(format!(
                "release {version} is faulty: its files have another policy than its signed document. It was not activated: report this to Netdata, and wait for the next release"
            ));
        }
        Ok(())
    }
}
