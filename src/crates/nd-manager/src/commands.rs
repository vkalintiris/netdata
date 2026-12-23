// SPDX-License-Identifier: GPL-3.0-or-later

//! What an administrator can ask for.
//!
//! A command changes the store, tells the service to look at it, and waits for what becomes of the Agent. It can die at
//! any point: until the release is activated nothing has changed, and from then on the service finds it by itself.

use crate::components::{detect, is_detected, is_present, pinned};
use crate::configuration::Configuration;
use crate::files::{self, Places, check_executable};
use crate::history::{Back, Changes, History};
use crate::installation::Installation;
use crate::package::Package;
use crate::run::duration;
use crate::service_lock::{holder, wake};
use crate::status::{self, Outcomes, Status, uptime};
use nd_release::document::{Component, Document, Install};
use nd_release::{
    CarriedOver, Installed, Layout, LayoutError, Platform, Refused, Release, ReleaseError,
    ReleaseId, SelectError, Selection, Store, StoreError, Version, Wanted,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

/// Prints a line. That nobody reads it, as with `| head`, must not end a command half way.
macro_rules! say {
    ($($text:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), $($text)*);
    }};
}

/// Why a command did not do what it was asked for. The code is for scripts: see [`crate::cli`].
#[derive(Debug)]
pub struct Failure {
    pub code: i32,
    pub message: String,
}

pub const FAILED: i32 = 1;
pub const USAGE: i32 = 2;
/// A rule forbids it. Nothing was changed.
pub const REFUSED: i32 = 3;
/// The new release failed, and the one before runs again.
pub const RETURNED: i32 = 4;
/// It was changed, but the Agent does not answer.
pub const NO_ANSWER: i32 = 5;
/// Another process changes the installation.
pub const BUSY: i32 = 6;

type Result<T> = std::result::Result<T, Failure>;

fn failure(code: i32, message: impl ToString) -> Failure {
    Failure {
        code,
        message: message.to_string(),
    }
}

fn failed(message: impl ToString) -> Failure {
    failure(FAILED, message)
}

fn refused(message: impl ToString) -> Failure {
    failure(REFUSED, message)
}

impl From<StoreError> for Failure {
    fn from(e: StoreError) -> Self {
        match &e {
            StoreError::Locked => failure(BUSY, e),
            StoreError::Refused(rule) => refused(match rule {
                Refused::OtherChannel { .. } => {
                    format!("{e}. It is 'channel' in /etc/netdata-manager/config.yaml")
                }
                Refused::Older { version, .. } => {
                    format!("{e}: nd-manager rollback {version} --from PATH")
                }
                Refused::BelowFloor { .. } => {
                    format!("{e}. Stay on the active release, or update to a newer one")
                }
                Refused::OtherVersion { .. } => e.to_string(),
            }),
            StoreError::NoSpace { .. } | StoreError::NoInodes { .. } => {
                failed(format!("{e}. Make room, then try again"))
            }
            StoreError::Damaged { .. } | StoreError::DamagedRelease { .. } => {
                failed(format!("{e}: nd-manager repair"))
            }
            StoreError::Document { .. } | StoreError::TooNew(_) => refused(e),
            _ => failed(e),
        }
    }
}

impl From<LayoutError> for Failure {
    fn from(e: LayoutError) -> Self {
        failed(e)
    }
}

impl From<ReleaseError> for Failure {
    fn from(e: ReleaseError) -> Self {
        refused(e)
    }
}

pub struct Commands<'a> {
    installation: Installation<'a>,
    platforms: Vec<Platform>,
}

/// A release that is ready to be activated.
struct Ready {
    release: Release,
    id: ReleaseId,
    chosen: BTreeSet<String>,
    wanted: Wanted,
    /// Whether the service returns by itself if it fails.
    is_trial: bool,
}

impl<'a> Commands<'a> {
    /// For commands that change something.
    pub fn as_root(package: &'a Package, places: &Places) -> Result<Self> {
        // SAFETY: geteuid() has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            return Err(failed("only root can do this: use sudo"));
        }
        Ok(Self::new(package, places.prepare().map_err(failed)?))
    }

    pub fn new(package: &'a Package, places: Places) -> Self {
        Commands {
            installation: Installation { package, places },
            platforms: Platform::of_this_system(),
        }
    }

    fn configuration(&self) -> Result<Configuration> {
        Configuration::load(&self.installation.places.configuration()).map_err(failed)
    }

    fn version(&self) -> Version {
        self.installation.package.version
    }

    /// Where the archives of a release come from.
    fn source(&self, from: Option<&Path>, how: &str) -> Result<Layout> {
        match from {
            Some(path) => Ok(Layout::open(path)?),
            // The downloader will make a layout, and this returns it.
            None => Err(failed(format!(
                "this version cannot download releases yet: copy one to this system, then run 'nd-manager {how} --from PATH'"
            ))),
        }
    }

    /// The archives that the store has already are enough.
    fn no_source(&self) -> Result<Layout> {
        let path = self.installation.places.empty_layout();
        let made = match std::fs::create_dir(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
            _ => std::fs::write(path.join("oci-layout"), r#"{"imageLayoutVersion":"1.0.0"}"#),
        };
        made.map_err(|e| failed(format!("{}: {e}", path.display())))?;
        Ok(Layout::open(&path)?)
    }

    fn verify_release(&self, layout: &Layout) -> Result<Release> {
        let signed = layout.signed_document(None)?;
        let keys = &self.installation.package.keys;
        let release = Release::verify(signed, keys, self.version(), SystemTime::now())?;
        self.installation
            .check_policy(&release, None)
            .map_err(refused)?;
        Ok(release)
    }

    pub fn update(&self, from: Option<&Path>, accept_major: bool, accept_held: bool) -> Result<()> {
        let configuration = self.configuration()?;
        let layout = self.source(from, "update")?;
        let release = self.verify_release(&layout)?;
        let (document, version) = (release.document(), release.document().version);
        let channel = configuration.channel.unwrap_or(self.version().channel());
        let wanted = Wanted {
            channel,
            rollback: None,
        };

        let mut store = self.installation.open()?;
        store.check(&release, wanted)?;
        let mut changes = self.installation.changes().map_err(failed)?;
        let active = store.active()?;
        let chosen = match &active {
            None => {
                if version < self.version() {
                    return Err(refused(format!(
                        "release {version} is older than this package ({}), and nothing tells whether an old release is still safe to install: get a newer one, or run 'nd-manager rollback {version} --from PATH' if you want this one",
                        self.version()
                    )));
                }
                self.first_choice(document, configuration.components)
            }
            Some(active) => {
                if active.build != document.build() {
                    if let Some(hold) = &changes.hold
                        && hold.covers(document.build(), channel)
                        && !accept_held
                    {
                        return Err(refused(format!(
                            "release {version} is held back, because this system left {}: {}. Wait for a newer release, or add --accept-held",
                            hold.version, hold.reason
                        )));
                    }
                    let major = active.build.version.major();
                    if version.major() > major && !accept_major {
                        return Err(refused(format!(
                            "release {version} is a new major version, which can change how things work: read its release notes, then add --accept-major"
                        )));
                    }
                }
                let carried = match &configuration.components {
                    Some(list) => pinned(&release, list, active, &self.platforms),
                    None => release.carry_over(&store.chosen(&active.id)?, active, &self.platforms),
                };
                let carried = carried.map_err(|e| self.cannot_select(e, document))?;
                self.tell(&carried, configuration.components.as_ref(), document);
                changes.new.extend(carried.new);
                carried.chosen
            }
        };
        let selection = self.select(&release, &chosen)?;
        changes
            .new
            .retain(|name| document.components.contains_key(name));
        match &active {
            None => self.tell_first_choice(&selection, document),
            Some(active) => {
                // The list was changed, or nothing needs them any more. The others were told.
                let gone = active.components.keys().filter(|name| {
                    let component = document.components.get(*name);
                    component.is_some_and(|c| c.artifact(&self.platforms).is_some())
                        && !selection.components().contains_key(*name)
                });
                for name in gone {
                    say!("Goes away: {name}");
                }
            }
        }
        let id = self.install(&mut store, &release, &selection, &layout)?;
        let ready = Ready {
            release,
            id,
            chosen,
            wanted,
            is_trial: true,
        };
        self.activate(store, active, ready, changes)
    }

    fn first_choice(
        &self,
        document: &Document,
        listed: Option<BTreeSet<String>>,
    ) -> BTreeSet<String> {
        listed.unwrap_or_else(|| detect(document, &self.platforms, is_present))
    }

    fn tell_first_choice(&self, selection: &Selection, document: &Document) {
        say!(
            "Components: {}",
            join(selection.components().keys().map(String::as_str))
        );
        let others = document.components.iter().filter(|(name, c)| {
            !selection.components().contains_key(*name) && c.artifact(&self.platforms).is_some()
        });
        for (name, component) in others {
            say!("Not installed: {name} ({})", component.description);
        }
    }

    fn tell(&self, carried: &CarriedOver, list: Option<&BTreeSet<String>>, document: &Document) {
        for loss in &carried.dropped {
            say!("Goes away: {loss}");
        }
        for name in list.into_iter().flatten() {
            if !document.components.contains_key(name) {
                say!(
                    "The configuration lists '{name}', which this release does not have: correct the list"
                );
            }
        }
        for name in &carried.new {
            say!(
                "New, not installed: {name} ({})",
                document.components[name].description
            );
        }
    }

    fn select(&self, release: &Release, chosen: &BTreeSet<String>) -> Result<Selection> {
        let selection = release.select(chosen, &self.platforms);
        selection.map_err(|e| self.cannot_select(e, release.document()))
    }

    fn cannot_select(&self, error: SelectError, document: &Document) -> Failure {
        match error {
            SelectError::Unknown(_) => failed(format!(
                "{error}. It has: {}",
                join(document.components.keys().map(String::as_str))
            )),
            SelectError::NotBuilt { .. } => refused(error),
            SelectError::Unsupported { .. } => refused(format!(
                "{error}, and no later one will be: this system stays on the version it has"
            )),
        }
    }

    fn install(
        &self,
        store: &mut Store,
        release: &Release,
        selection: &Selection,
        layout: &Layout,
    ) -> Result<ReleaseId> {
        check_executable(&self.installation.places.store()).map_err(failed)?;
        say!("Installing {}", release.document().version);
        Ok(store.install(release, selection, layout)?)
    }

    /// The last step of every change.
    fn activate(
        &self,
        mut store: Store,
        active: Option<Installed>,
        ready: Ready,
        mut changes: Changes,
    ) -> Result<()> {
        let version = ready.release.document().version;
        if active.as_ref().is_some_and(|a| a.id == ready.id) {
            // Only the choice may be another one, and then nothing has to start again.
            store.activate(&ready.id, &ready.chosen, ready.wanted)?;
            self.save_new(&store, changes, &ready.id)?;
            say!("{version} with these components is already active");
            // In case an earlier command could not tell.
            wake(&self.installation.places.lock()).map_err(failed)?;
            return Ok(());
        }
        self.installation
            .check_policy(&ready.release, Some(&ready.id))
            .map_err(refused)?;

        let back = match &active {
            Some(active) if ready.is_trial => self.way_back(&store, active, &changes, &ready.id)?,
            _ => None,
        };
        let active = active.map(|a| a.id);
        let number = changes.add(active.as_ref(), ready.id.clone(), back, None);
        self.save_new(&store, changes, &ready.id)?;
        store.activate(&ready.id, &ready.chosen, ready.wanted)?;
        // The service may need it.
        drop(store);
        self.wait_for_outcome(number, version)
    }

    fn save_new(&self, store: &Store, mut changes: Changes, id: &ReleaseId) -> Result<()> {
        let installed = store
            .active()?
            .filter(|active| active.id == *id)
            .map(|active| active.components);
        changes
            .new
            .retain(|name| !installed.as_ref().is_some_and(|c| c.contains_key(name)));
        self.installation.save(store, &changes).map_err(failed)
    }

    /// Where the service returns to if the new release fails: to the active one, unless nobody knows yet whether that
    /// works. Then to where that one would return.
    fn way_back(
        &self,
        store: &Store,
        active: &Installed,
        changes: &Changes,
        new: &ReleaseId,
    ) -> Result<Option<Back>> {
        let history: History = files::load(&self.installation.places.history()).unwrap_or_default();
        let trial = match &history.now {
            Some(now) if now.release == active.id => {
                now.trial.as_ref().and_then(|t| t.back.clone())
            }
            _ => changes.of(&active.id).and_then(|c| c.back.clone()),
        };
        let installed = store.releases()?;
        let back = match trial.filter(|back| installed.contains(&back.release)) {
            Some(back) => back,
            None => Back {
                release: active.id.clone(),
                chosen: store.chosen(&active.id)?,
            },
        };
        Ok(Some(back).filter(|back| back.release != *new))
    }

    fn wait_for_outcome(&self, change: u64, version: Version) -> Result<()> {
        let (lock, file) = (
            self.installation.places.lock(),
            self.installation.places.status(),
        );
        let timing = self.installation.package.timing;
        if !wake(&lock).map_err(failed)? {
            say!("{version} is active. The service does not run, and starts it the next time");
            return Ok(());
        }
        say!("Starting {version}");
        let give_up_at = Instant::now() + timing.patience;
        loop {
            // First, because the service writes its last word before it ends.
            let runs = holder(&lock).map_err(failed)?.is_some();
            let outcome = files::load::<Status>(&file).ok().and_then(|s| s.outcome);
            if let Some(outcome) = outcome.filter(|o| o.change >= change) {
                if outcome.change > change {
                    return Err(failure(
                        NO_ANSWER,
                        format!(
                            "another command replaced {version} meanwhile: see 'nd-manager status'"
                        ),
                    ));
                }
                return match outcome.result {
                    Outcomes::Runs => {
                        say!("{version} runs");
                        Ok(())
                    }
                    Outcomes::Returned(reason) => Err(failure(
                        RETURNED,
                        format!(
                            "{version} failed: {reason}. The release before is active again: see 'nd-manager status'"
                        ),
                    )),
                    Outcomes::Fails(reason) => Err(failure(
                        NO_ANSWER,
                        format!(
                            "{version} is active, but fails: {reason}. See the log of the service, and 'nd-manager rollback' for the way back"
                        ),
                    )),
                };
            }
            if !runs {
                return Err(failure(
                    NO_ANSWER,
                    format!(
                        "{version} is active, but the service stopped before it answered. It starts it the next time"
                    ),
                ));
            }
            if Instant::now() >= give_up_at {
                return Err(failure(
                    NO_ANSWER,
                    format!(
                        "{version} is active, and still starting after {}: 'nd-manager status' tells how it goes on",
                        duration(timing.patience)
                    ),
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn rollback(&self, version: Option<Version>, from: Option<&Path>) -> Result<()> {
        let mut store = self.installation.open()?;
        let mut changes = self.installation.changes().map_err(failed)?;
        let active = store.active()?;
        let target = store.rollback_target()?;
        let id = match (version, from) {
            (Some(_), Some(_)) => None,
            (None, Some(_)) => return Err(failure(USAGE, "name the version to return to")),
            (None, None) => Some(
                target
                    .as_ref()
                    .ok_or_else(|| self.nothing_to_return_to(&store))?
                    .id
                    .clone(),
            ),
            (Some(version), None) => match [&active, &target]
                .into_iter()
                .flatten()
                .find(|release| release.build.version == version)
            {
                Some(release) => Some(release.id.clone()),
                None => Some(
                    store
                        .releases()?
                        .into_iter()
                        .find(|id| id.version() == version)
                        .ok_or_else(|| {
                            failed(format!(
                                "{version} is not on this system any more, and this version of nd-manager cannot download releases yet: run 'nd-manager rollback {version} --from PATH'"
                            ))
                        })?,
                ),
            },
        };
        let ready = match id {
            Some(id) => {
                let release = store.release(&id)?;
                self.installation
                    .check_policy(&release, None)
                    .map_err(refused)?;
                let chosen = store.chosen(&id)?;
                self.ready_to_return(&store, active.as_ref(), release, chosen, Some(id))?
            }
            None => {
                let layout = self.source(from, "rollback")?;
                let release = self.verify_release(&layout)?;
                if version != Some(release.document().version) {
                    return Err(refused(format!(
                        "this is release {}: name that version to return to it",
                        release.document().version
                    )));
                }
                let chosen = match &active {
                    None => {
                        let listed = self.configuration()?.components;
                        self.first_choice(release.document(), listed)
                    }
                    Some(active) => {
                        let chosen = store.chosen(&active.id)?;
                        let carried = release.carry_over(&chosen, active, &self.platforms);
                        let carried =
                            carried.map_err(|e| self.cannot_select(e, release.document()))?;
                        self.tell(&carried, None, release.document());
                        carried.chosen
                    }
                };
                let mut ready =
                    self.ready_to_return(&store, active.as_ref(), release, chosen, None)?;
                let selection = self.select(&ready.release, &ready.chosen)?;
                ready.id = self.install(&mut store, &ready.release, &selection, &layout)?;
                ready
            }
        };
        if let Some(active) = &active {
            let target = store.release(&ready.id)?;
            let selection = self.select(&target, &ready.chosen)?;
            let names: BTreeSet<_> = selection.components().keys().collect();
            let now: BTreeSet<_> = active.components.keys().collect();
            for name in now.difference(&names) {
                say!("Goes away: {name}");
            }
            for name in names.difference(&now) {
                say!("Comes back: {name}");
            }
            if ready.release.document().build() < active.build {
                changes.hold(active.build, "an administrator returned from it".into());
            }
        }
        self.activate(store, active, ready, changes)
    }

    fn ready_to_return(
        &self,
        store: &Store,
        active: Option<&Installed>,
        release: Release,
        chosen: BTreeSet<String>,
        id: Option<ReleaseId>,
    ) -> Result<Ready> {
        let build = release.document().build();
        if let Some(active) = active
            && build > active.build
        {
            return Err(refused(format!(
                "{} is newer than the active {}: that is an update, not a rollback",
                build.version, active.build.version
            )));
        }
        let wanted = Wanted {
            channel: build.version.channel(),
            rollback: Some(build.version),
        };
        store.check(&release, wanted)?;
        let id = match id {
            Some(id) => id,
            None => ReleaseId::new(&release, &self.select(&release, &chosen)?),
        };
        Ok(Ready {
            release,
            id,
            chosen,
            wanted,
            is_trial: false,
        })
    }

    fn nothing_to_return_to(&self, store: &Store) -> Failure {
        let versions = store.releases().unwrap_or_default();
        let versions: BTreeSet<String> =
            versions.iter().map(|id| id.version().to_string()).collect();
        refused(format!(
            "there is no earlier release that this system can return to. Installed: {}. Name another one with 'nd-manager rollback VERSION --from PATH'",
            join(versions.iter().map(String::as_str))
        ))
    }

    /// The store, the active release as it was signed, and what was chosen of it.
    fn for_components(&self) -> Result<(Store, Installed, Release, BTreeSet<String>)> {
        if self.configuration()?.components.is_some() {
            return Err(refused(format!(
                "{} lists the components: change 'components' there, then run 'nd-manager update'",
                self.installation.places.configuration().display()
            )));
        }
        let store = self.installation.open()?;
        let active = store.active()?.ok_or_else(|| {
            refused("no release is installed: run 'nd-manager update --from PATH' first")
        })?;
        let release = store.release(&active.id)?;
        self.installation
            .check_policy(&release, None)
            .map_err(refused)?;
        let chosen = store.chosen(&active.id)?;
        Ok((store, active, release, chosen))
    }

    pub fn add(&self, names: &[String], from: Option<&Path>) -> Result<()> {
        let (store, active, release, mut chosen) = self.for_components()?;
        chosen.extend(names.iter().cloned());
        let selection = self.select(&release, &chosen)?;
        let missing = selection.components().iter();
        let missing: Vec<_> = missing
            .filter(|(name, _)| !active.components.contains_key(*name))
            .map(|(name, _)| name.as_str())
            .collect();
        if !missing.is_empty() {
            say!("Adds: {}", join(missing.into_iter()));
        }
        self.change_components(store, active, release, chosen, from)
    }

    pub fn remove(&self, names: &[String], from: Option<&Path>) -> Result<()> {
        let (store, active, release, mut chosen) = self.for_components()?;
        let components = &release.document().components;
        for name in names {
            match components.get(name) {
                Some(component) if component.install == Install::Required => {
                    return Err(refused(format!("every system needs '{name}'")));
                }
                Some(_) if active.components.contains_key(name) => {}
                _ => {
                    let installed = join(active.components.keys().map(String::as_str));
                    return Err(failed(format!(
                        "'{name}' is not installed. Installed: {installed}"
                    )));
                }
            }
            chosen.remove(name);
        }
        let selection = self.select(&release, &chosen)?;
        for name in names {
            if selection.components().contains_key(name) {
                let users = selection.components().keys();
                let users = users.filter(|user| components[*user].requires.contains(name));
                say!(
                    "'{name}' stays, because these need it: {}",
                    join(users.map(String::as_str))
                );
            }
        }
        let gone = active.components.keys();
        let gone = gone.filter(|name| !selection.components().contains_key(*name));
        let gone: Vec<_> = gone.map(String::as_str).collect();
        if !gone.is_empty() {
            say!("Goes away: {}", join(gone.into_iter()));
        }
        self.change_components(store, active, release, chosen, from)
    }

    fn change_components(
        &self,
        mut store: Store,
        active: Installed,
        release: Release,
        chosen: BTreeSet<String>,
        from: Option<&Path>,
    ) -> Result<()> {
        let version = release.document().version;
        let selection = self.select(&release, &chosen)?;
        let layout = match from {
            Some(_) => self.source(from, "")?,
            None => self.no_source()?,
        };
        check_executable(&self.installation.places.store()).map_err(failed)?;
        let id = match store.install(&release, &selection, &layout) {
            // The downloader will get it.
            Err(StoreError::Layout {
                component,
                source: LayoutError::Missing { .. },
            }) if from.is_none() => {
                return Err(failed(format!(
                    "this needs the archive of '{component}', which is not on this system any more or never was, and this version cannot download it yet: copy release {version} to this system, then add '--from PATH' to this command"
                )));
            }
            other => other?,
        };
        let ready = Ready {
            release,
            id,
            chosen,
            wanted: Wanted {
                channel: version.channel(),
                rollback: None,
            },
            is_trial: true,
        };
        let changes = self.installation.changes().map_err(failed)?;
        self.activate(store, Some(active), ready, changes)
    }

    /// Compares the files of the active release with those that were installed.
    pub fn verify(&self) -> Result<()> {
        let store = self.installation.open()?;
        let active = store
            .active()?
            .ok_or_else(|| failed("no release is installed"))?;
        self.compare(&store, &active)
    }

    fn compare(&self, store: &Store, active: &Installed) -> Result<()> {
        let version = active.build.version;
        let changes = store.verify(&active.id)?;
        if changes.is_empty() {
            say!("All files of {version} are as they were installed");
            return Ok(());
        }
        for change in &changes {
            say!("{change}");
        }
        Err(failed(format!(
            "{} files of {version} were changed. Configuration belongs into /etc/netdata, not into a release. The next update brings them back",
            changes.len()
        )))
    }

    /// Makes a store usable again that says that it is damaged.
    pub fn repair(&self) -> Result<()> {
        let places = &self.installation.places;
        let store = self
            .installation
            .when_free(|| Store::repair(&places.store(), self.version()))?;
        if let Err(e) = self.installation.changes() {
            say!("Forgets which releases are held back: {e}");
            let history = files::load(&places.history()).unwrap_or_default();
            let changes = Changes::known_from(&history);
            self.installation.save(&store, &changes).map_err(failed)?;
        }
        let active = store.active()?;
        let result = match &active {
            Some(active) => {
                say!("{} is active", active.build.version);
                self.compare(&store, active)
            }
            None => {
                let ids = store.releases()?;
                let versions: BTreeSet<_> = ids.iter().map(|id| id.version().to_string()).collect();
                Err(failed(if versions.is_empty() {
                    "no release is installed: run 'nd-manager update --from PATH'".into()
                } else {
                    format!(
                        "nobody can tell any more which release was active. Installed: {}. Choose one with 'nd-manager rollback VERSION'",
                        join(versions.iter().map(String::as_str))
                    )
                }))
            }
        };
        drop(store);
        wake(&places.lock()).map_err(failed)?;
        result
    }

    /// Works for every user. What cannot be read is left out, with the reason.
    pub fn status(&self, as_json: bool) -> Result<()> {
        let places = &self.installation.places;
        let service = status::read(&places.status());
        let active = self.installation.active();
        let changes = self.installation.changes();
        let history: std::result::Result<History, String> = files::load(&places.history());
        let configuration = Configuration::load(&places.configuration());
        let mut problems: Vec<String> = Vec::new();
        problems.extend(service.iter().filter_map(|s| s.problem.clone()));
        problems.extend(active.as_ref().err().cloned());
        problems.extend(changes.as_ref().err().cloned());
        problems.extend(history.as_ref().err().cloned());
        problems.extend(configuration.as_ref().err().cloned());
        problems.dedup();
        let (active, changes, history, configuration) = (
            active.unwrap_or_default(),
            changes.unwrap_or_default(),
            history.unwrap_or_default(),
            configuration.unwrap_or_default(),
        );

        let trial = history.now.as_ref().and_then(|now| {
            let trial = now.trial.as_ref()?;
            let is_active = active.as_ref().is_some_and(|a| a.id == now.release);
            is_active.then(|| {
                json!({
                    "returns_to": trial.back.as_ref().map(|b| b.release.version()),
                    "failures": now.failures,
                    "reason": now.reason,
                })
            })
        });
        let failed = active
            .as_ref()
            .and_then(|a| changes.of(&a.id)?.failed.as_ref());
        let build = active.as_ref().map(|a| a.build);
        let hold = changes
            .hold
            .as_ref()
            .filter(|h| build.is_none_or(|b| h.build() > b));
        let running = service.as_ref().and_then(|s| {
            let release = s.release.as_ref()?;
            Some(json!({
                "release": release,
                "version": release.version(),
                "answers": s.answers,
                "seconds": uptime().saturating_sub(s.since),
            }))
        });
        let value = json!({
            "package": self.version(),
            "package_needed": active.as_ref().and_then(|a| a.needs_manager.clone()),
            "channel": configuration.channel.unwrap_or(self.version().channel()),
            "service": service.as_ref().map(|s| json!({"pid": s.pid})),
            "running": running,
            "active": active.as_ref().map(|a| json!({"release": a.id, "version": a.build.version})),
            "trial": trial,
            "returned": failed.map(|f| json!({"from": f.release.version(), "reason": f.reason})),
            "held": hold.map(|h| json!({"version": h.version, "reason": h.reason})),
            "components": active.as_ref().and_then(|a| self.components(a, &changes)),
            "components_fixed": configuration.components.is_some(),
            "problems": problems,
        });
        if as_json {
            say!("{value:#}");
        } else {
            say!("{}", describe(&value).trim_end());
        }
        Ok(())
    }

    fn components(&self, active: &Installed, changes: &Changes) -> Option<Value> {
        // Everybody may read the store, but only root can open it. Its document can be for a later nd-manager.
        let file = active.tree.parent()?.join("release.json");
        let document: Document = serde_json::from_slice(&files::read(&file).ok()??).ok()?;
        let others = document.components.iter().filter(|(name, c)| {
            !active.components.contains_key(*name) && c.artifact(&self.platforms).is_some()
        });
        let group = |name: &str, component: &Component| {
            if changes.new.contains(name) {
                "new"
            } else if component.install == Install::Default {
                "declined"
            } else if is_detected(component, is_present) {
                "detected"
            } else {
                "available"
            }
        };
        let mut groups: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
        for (name, component) in others {
            groups.entry(group(name, component)).or_default().push(name);
        }
        let mut value = json!({"installed": active.components.keys().collect::<Vec<_>>()});
        for name in ["new", "declined", "detected", "available"] {
            value[name] = json!(groups.remove(name).unwrap_or_default());
        }
        Some(value)
    }
}

fn join<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<_> = names.collect();
    if names.is_empty() {
        return "none".into();
    }
    names.join(", ")
}

/// The same for people.
fn describe(status: &Value) -> String {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let mut lines: Vec<(&str, String)> = Vec::new();
    let (active, running) = (&status["active"], &status["running"]);
    lines.push((
        "Active",
        match active {
            Value::Null => "nothing is installed".into(),
            active => text(&active["version"]),
        },
    ));
    lines.push((
        "Running",
        match running {
            Value::Null if status["service"].is_null() => "no, the service does not run".into(),
            Value::Null => "no".into(),
            running => {
                let time = duration(Duration::from_secs(
                    running["seconds"].as_u64().unwrap_or(0),
                ));
                let how = if running["answers"] == true {
                    format!("yes, for {time}")
                } else {
                    format!("for {time}, but the Agent does not answer yet")
                };
                if running["release"] == active["release"] {
                    how
                } else {
                    format!("{} still, {how}", text(&running["version"]))
                }
            }
        },
    ));
    if let Value::Object(trial) = &status["trial"] {
        let mut line = match &trial["returns_to"] {
            Value::Null => "until it has run for a while".to_owned(),
            back => format!("nd-manager returns to {} if it fails", text(back)),
        };
        if let Some(reason) = trial["reason"].as_str() {
            line += &format!(". It failed {} times: {reason}", trial["failures"]);
        }
        lines.push(("On trial", line));
    }
    if let Value::Object(from) = &status["returned"] {
        lines.push((
            "Returned",
            format!("from {}: {}", text(&from["from"]), text(&from["reason"])),
        ));
    }
    if let Value::Object(hold) = &status["held"] {
        let (version, reason) = (text(&hold["version"]), text(&hold["reason"]));
        lines.push(("Held back", format!("{version} and older: {reason}")));
    }
    lines.push(("Channel", text(&status["channel"])));
    if let Value::Object(components) = &status["components"] {
        for (title, key) in [
            ("Components", "installed"),
            ("New", "new"),
            ("Declined", "declined"),
            ("Fits this system", "detected"),
            ("Available", "available"),
        ] {
            let names = components[key].as_array().into_iter().flatten();
            let names: Vec<_> = names.filter_map(Value::as_str).collect();
            if !names.is_empty() {
                lines.push((title, names.join(", ")));
            }
        }
        if status["components_fixed"] == true {
            lines.push(("", "the configuration lists the components".into()));
        }
    }
    let package = text(&status["package"]);
    lines.push((
        "Package",
        match status["package_needed"].as_str() {
            None => package,
            Some(needed) => format!("{package}, but the active release needs {needed}: update it"),
        },
    ));
    for problem in status["problems"].as_array().into_iter().flatten() {
        lines.push(("Problem", text(problem)));
    }
    let lines = lines.into_iter();
    lines
        .map(|(title, text)| format!("{title:<17} {text}\n"))
        .collect()
}
