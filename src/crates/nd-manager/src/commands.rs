// SPDX-License-Identifier: GPL-3.0-or-later

//! What an administrator can ask for.
//!
//! A command changes the store, tells the service to look at it, and waits for what becomes of the Agent. It can die at
//! any point: until the release is activated nothing has changed, and from then on the service finds it by itself.
//!
//! The service updates with the same code, as a process of its own. That one never needs an answer: what does is left
//! alone, and `status` shows it. Whatever an administrator asks for goes first.

use crate::checks::{self, Checks, Newest, Reason, Waits};
use crate::components::{detect, is_detected, is_present, pinned};
use crate::configuration::{Configuration, LocalTime, Updates, Window};
use crate::download::{Downloads, make_layout};
use crate::files::{self, Places, check_executable};
use crate::history::{Back, Changes, History, Hold};
use crate::installation::Installation;
use crate::libraries;
use crate::migrate::Before;
use crate::migrate::progress::Progress;
use crate::package::Package;
use crate::run::duration;
use crate::schedule::{Clock, Schedule};
use crate::service_lock::{holder, signal, wake};
use crate::status::{self, Outcomes, Status, Updater, uptime};
use nd_release::document::{Component, Document, Install};
use nd_release::{
    Build, CarriedOver, Channel, DocumentError, Installed, Layout, LayoutError, Platform, Refused,
    Release, ReleaseError, ReleaseId, SelectError, Selection, SignedDocument, Store, StoreError,
    Version, Wanted,
};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

/// Prints a line. That nobody reads it, as with `| head`, must not end a command half way.
#[macro_export]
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
    /// Nothing is wrong, but the release has to wait for this.
    waits: Option<Reason>,
    /// Nothing on this system has to change: later the same command may succeed.
    pub is_passing: bool,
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

impl Failure {
    pub fn new(code: i32, message: impl Display) -> Self {
        Failure {
            code,
            message: message.to_string(),
            waits: None,
            is_passing: code == BUSY,
        }
    }

    pub fn failed(message: impl Display) -> Self {
        Failure::new(FAILED, message)
    }

    pub fn refused(message: impl Display) -> Self {
        Failure::new(REFUSED, message)
    }

    /// For what depends on others, such as a source that does not answer or has an old copy.
    pub fn passing(self) -> Self {
        Failure {
            is_passing: true,
            ..self
        }
    }

    fn waits(reason: Reason, message: impl Display) -> Self {
        Failure {
            waits: Some(reason),
            ..Failure::refused(message)
        }
    }
}

impl From<StoreError> for Failure {
    fn from(e: StoreError) -> Self {
        match &e {
            StoreError::Locked => Failure::new(BUSY, e),
            StoreError::Refused(rule) => Failure::refused(match rule {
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
                Failure::failed(format!("{e}. Make room, then try again"))
            }
            StoreError::Damaged { .. } | StoreError::DamagedRelease { .. } => {
                Failure::failed(format!("{e}: nd-manager repair"))
            }
            StoreError::Document { .. } | StoreError::TooNew(_) => Failure::refused(e),
            _ => Failure::failed(e),
        }
    }
}

impl From<LayoutError> for Failure {
    fn from(e: LayoutError) -> Self {
        Failure::failed(e)
    }
}

impl From<ReleaseError> for Failure {
    fn from(e: ReleaseError) -> Self {
        Failure::refused(e)
    }
}

pub struct Commands<'a> {
    pub installation: Installation<'a>,
    platforms: Vec<Platform>,
}

/// What the administrator said yes to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Accept {
    pub major: bool,
    /// A release that this system left.
    pub held: bool,
    /// The same, once it has been held back for long enough.
    pub held_for_long: bool,
    /// Another choice of components of the active release, that failed.
    pub failed: bool,
}

/// What a command is about to do.
struct Change {
    release: Release,
    selection: Selection,
    id: ReleaseId,
    chosen: BTreeSet<String>,
    wanted: Wanted,
    /// The release that is active now.
    active: Option<Installed>,
    changes: Changes,
    /// Whether the service returns by itself if it fails.
    is_trial: bool,
    /// What the administrator has to know.
    told: Vec<String>,
}

impl Change {
    /// Then only the choice may be another one, and nothing has to start again.
    fn is_active(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.id == self.id)
    }
}

/// The components of a first installation.
#[derive(Default)]
struct Choice {
    chosen: BTreeSet<String>,
    told: Vec<String>,
    /// Those that no earlier installation of this system had.
    new: BTreeSet<String>,
}

/// A change whose outcome is not known yet.
pub struct Activated {
    /// The number of the change.
    number: u64,
    version: Version,
    /// The service got to know.
    runs: bool,
}

/// Where the archives come from that the store does not have.
enum Source<'a> {
    File(Layout),
    Registry {
        configuration: &'a Configuration,
        /// Once they are needed.
        downloads: Option<Box<Downloads>>,
        /// The number of the source to begin with.
        first: usize,
        /// How many bytes must stay free after the installation.
        spare: u64,
    },
}

/// What a registry has under the name that was asked for.
enum Offer {
    Release(Box<Release>),
    /// This package cannot read it, for this reason.
    TooNew(String),
}

impl<'a> Commands<'a> {
    /// For commands that change something.
    pub fn as_root(package: &'a Package, places: &Places) -> Result<Self> {
        // SAFETY: geteuid() has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            return Err(Failure::failed("only root can do this: use sudo"));
        }
        // Directories get their mode at once. If this process died before it could correct one, the Agent would not reach
        // its release.
        // SAFETY: umask() has no preconditions.
        unsafe { libc::umask(0o022) };
        Ok(Self::new(
            package,
            places.prepare().map_err(Failure::failed)?,
        ))
    }

    pub fn new(package: &'a Package, places: Places) -> Self {
        Commands {
            installation: Installation { package, places },
            platforms: Platform::of_this_system(),
        }
    }

    pub fn configuration(&self) -> Result<Configuration> {
        Configuration::load(&self.installation.places.configuration()).map_err(Failure::failed)
    }

    pub fn version(&self) -> Version {
        self.installation.package.version
    }

    fn channel(&self, configuration: &Configuration) -> Channel {
        match (configuration.updates, configuration.channel) {
            (Updates::On | Updates::Off, Some(channel)) => channel,
            _ => self.version().channel(),
        }
    }

    fn changes(&self) -> Result<Changes> {
        self.installation.changes().map_err(Failure::failed)
    }

    /// Stops an update that the service runs, so that whoever asks for something does not wait for it. It can be stopped
    /// at any point, like every command.
    fn go_first(&self) -> Result<()> {
        let service = status::read(&self.installation.places.status());
        let updater = service.and_then(|s| s.updater).filter(Updater::runs);
        let Some(updater) = updater else {
            return Ok(());
        };
        say!("Stopping the update that the service runs");
        let pid = updater.pid as libc::pid_t;
        signal(pid, libc::SIGTERM, || Ok(updater.runs())).map_err(Failure::failed)?;
        let give_up_at = Instant::now() + self.installation.package.timing.lock;
        while updater.runs() && Instant::now() < give_up_at {
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn verify_release(&self, signed: SignedDocument) -> std::result::Result<Release, ReleaseError> {
        let keys = &self.installation.package.keys;
        Release::verify(signed, keys, self.version(), SystemTime::now())
    }

    fn check_policy(&self, release: &Release) -> Result<()> {
        let checked = self.installation.check_policy(release, None);
        checked.map_err(|e| Failure::waits(Reason::Package, e))
    }

    pub fn update(&self, from: Option<&Path>, accept: Accept) -> Result<()> {
        let accept = Accept {
            failed: true,
            ..accept
        };
        self.go_first()?;
        let configuration = self.configuration()?;
        let activated = match from {
            Some(path) => {
                let layout = Layout::open(path)?;
                let release = self.verify_release(layout.signed_document(None)?)?;
                self.apply(&mut Source::File(layout), |store| {
                    self.plan_update(store, &release, &configuration, accept)
                })?
            }
            None => {
                let mut session = Session::open(self, &configuration)?;
                let result = session.update(accept, None);
                session.clear(&result);
                session.end(&result);
                result?
            }
        };
        self.wait_for_outcome(activated)
    }

    /// The update that the service runs. Nobody is there to answer, so a release that needs an answer waits, and that is
    /// no error. Nobody waits for the outcome either.
    pub fn update_unattended(&self) -> Result<()> {
        let configuration = self.configuration()?;
        let mut session = Session::open(self, &configuration)?;
        let accept = Accept {
            held_for_long: true,
            ..Accept::default()
        };
        let result = session.update(accept, configuration.window.as_ref());
        session.clear(&result);
        session.end(&result);
        match result {
            Err(Failure {
                waits: Some(_),
                message,
                ..
            }) => {
                say!("{message}");
                Ok(())
            }
            other => other.map(drop),
        }
    }

    /// Downloads and activates the first release, with this much room to spare. For a migration.
    pub fn install_first(&self, spare: u64) -> Result<()> {
        let configuration = self.configuration()?;
        let mut session = Session::open(self, &configuration)?;
        if let Source::Registry { spare: room, .. } = &mut session.source {
            *room = spare;
        }
        let result = session.update(Accept::default(), None);
        session.end(&result);
        result.map(drop).map_err(|e| match e.code {
            // A later release may be another one.
            REFUSED => e.passing(),
            _ => e,
        })
    }

    /// Whether a release that failed has been held back for long enough. To be asked with the store open: an administrator
    /// can leave the release during a download, and that is another hold.
    fn is_over(&self, hold: &Hold) -> Result<bool> {
        let schedule: Schedule =
            files::load(&self.installation.places.schedule()).map_err(Failure::failed)?;
        let timing = &self.installation.package.timing;
        let left = schedule.held_left_at(hold, timing, &Clock::now());
        Ok(left == Some(Duration::ZERO))
    }

    /// Looks for a newer release, and changes nothing.
    pub fn check(&self) -> Result<()> {
        let configuration = self.configuration()?;
        let mut session = Session::open(self, &configuration)?;
        let result = session.look();
        session.end(&result);
        match result {
            Ok(version) => {
                say!("{version} is active, and there is no newer release");
                Ok(())
            }
            Err(Failure {
                waits: Some(_),
                message,
                ..
            }) => {
                say!("{message}");
                Ok(())
            }
            Err(other) => Err(other),
        }
    }

    /// Makes a plan with the store, and gets the archives that it needs. The store is not open during a download, which
    /// can take long, so afterwards the plan is made again.
    fn prepare(
        &self,
        source: &mut Source,
        needs_archives: impl Fn(&Change) -> bool,
        plan: impl Fn(&Store) -> Result<Change>,
    ) -> Result<(Store, Change)> {
        let mut told = Vec::new();
        loop {
            let store = self.installation.open()?;
            let change = plan(&store)?;
            if told != change.told {
                for line in &change.told {
                    say!("{line}");
                }
                told.clone_from(&change.told);
            }
            let Source::Registry {
                configuration,
                downloads,
                first,
                spare,
            } = source
            else {
                return Ok((store, change));
            };
            if !needs_archives(&change) {
                return Ok((store, change));
            }
            check_executable(&self.installation.places.store()).map_err(Failure::failed)?;
            let Some(downloads) = downloads else {
                let missing = store.missing(&change.selection, |archive| archive.size);
                if missing.is_ok_and(|missing| missing.is_empty()) {
                    return Ok((store, change));
                }
                drop(store);
                // Also if there is no room: an earlier download may take it, or be what is missing.
                *downloads = Some(Downloads::open(&self.installation, configuration)?.into());
                continue;
            };
            downloads.keep_only(&change.selection);
            let spare = Cell::new(*spare);
            let missing = store.missing(&change.selection, |archive| {
                downloads.left(archive).saturating_add(spare.take())
            });
            if let Err(StoreError::NoSpace { .. } | StoreError::NoInodes { .. }) = missing {
                downloads.clear();
            }
            let missing = missing?.into_iter().map(|(_, archive)| archive);
            let missing: Vec<_> = missing.filter(|a| !downloads.has(&a.digest)).collect();
            if missing.is_empty() {
                return Ok((store, change));
            }
            drop(store);
            say!("Downloading {}", change.release.document().version);
            downloads.archives(&missing, *first)?;
        }
    }

    /// Does something with the archives, and then removes those that were downloaded. After an error, those that are right
    /// stay: a release that cannot be installed is not downloaded again for each attempt.
    fn with_archives<T>(
        &self,
        source: &mut Source,
        work: impl FnOnce(&Layout) -> std::result::Result<T, StoreError>,
    ) -> Result<T> {
        check_executable(&self.installation.places.store()).map_err(Failure::failed)?;
        let downloads = match source {
            Source::File(layout) => return Ok(work(layout)?),
            Source::Registry { downloads, .. } => downloads.as_mut(),
        };
        let layout = match &downloads {
            Some(downloads) => downloads.layout()?,
            None => self.no_archives()?,
        };
        let result = work(&layout);
        match (downloads, &result) {
            (Some(downloads), Ok(_)) => downloads.clear(),
            (Some(downloads), Err(StoreError::Unpack { .. } | StoreError::Layout { .. })) => {
                downloads.check();
            }
            _ => {}
        }
        Ok(result?)
    }

    /// For changes that need only what the store has.
    fn no_archives(&self) -> Result<Layout> {
        let path = self.installation.places.empty_layout();
        make_layout(&path, 0o755)
            .map_err(|e| Failure::failed(format!("{}: {e}", path.display())))?;
        Ok(Layout::open(&path)?)
    }

    /// Installs and activates what the plan says. None if it was active already.
    fn apply(
        &self,
        source: &mut Source,
        plan: impl Fn(&Store) -> Result<Change>,
    ) -> Result<Option<Activated>> {
        let (store, change) = self.prepare(source, |change| !change.is_active(), plan)?;
        self.install(source, store, change)
    }

    fn install(
        &self,
        source: &mut Source,
        mut store: Store,
        change: Change,
    ) -> Result<Option<Activated>> {
        if !change.is_active() {
            say!("Installing {}", change.release.document().version);
        }
        self.with_archives(source, |layout| {
            store.install(&change.release, &change.selection, layout)
        })?;
        self.activate(store, change)
    }

    fn plan_update(
        &self,
        store: &Store,
        release: &Release,
        configuration: &Configuration,
        accept: Accept,
    ) -> Result<Change> {
        let (document, version) = (release.document(), release.document().version);
        let wanted = Wanted {
            channel: self.channel(configuration),
            rollback: None,
        };
        store.check(release, wanted)?;
        let mut changes = self.changes()?;
        let active = store.active()?;
        let mut told;
        let build = active.as_ref().map(|a| a.build);
        let installed = store.releases()?;
        if build != Some(document.build())
            && let Some(hold) = &changes.hold
            && hold.covers(document.build(), wanted.channel)
            && !accept.held
            && !(accept.held_for_long && self.is_over(hold)?)
        {
            return Err(Failure::waits(
                Reason::Held,
                format!(
                    "release {version} is held back, because this system left {}: {}. Wait for a newer release, or run 'nd-manager update --accept-held'",
                    hold.version, hold.reason
                ),
            ));
        }
        // Of a system that lost its active release, the newest one tells what it had.
        let major = match &build {
            Some(build) => Some(build.version.major()),
            None => installed.iter().map(|id| id.version().major()).max(),
        };
        // With 'updates: package', whoever installed the package has decided.
        let is_of_package = configuration.updates == Updates::Package && version == self.version();
        let accepts_major = accept.major || is_of_package;
        if major.is_some_and(|major| version.major() > major) && !accepts_major {
            return Err(Failure::waits(
                Reason::Major,
                format!(
                    "release {version} is a new major version, which can change how things work: read its release notes, then run 'nd-manager update --accept-major'"
                ),
            ));
        }
        self.check_policy(release)?;
        let chosen = match &active {
            None => {
                if version < self.version() {
                    return Err(Failure::refused(format!(
                        "release {version} is older than this package ({}), and nothing tells whether an old release is still safe to install: get a newer one, or run 'nd-manager rollback {version} --from PATH' if you want this one",
                        self.version()
                    )));
                }
                let newest = installed.iter().map(ReleaseId::version);
                let newest = newest.filter(|v| v.channel() == wanted.channel).max();
                if let Some(newest) = newest.filter(|newest| version < *newest) {
                    return Err(Failure::refused(format!(
                        "release {version} is older than {newest}, which is installed: choose one with 'nd-manager rollback VERSION'"
                    )));
                }
                let choice = self.first_choice(release, configuration)?;
                told = choice.told;
                changes.new.extend(choice.new);
                choice.chosen
            }
            Some(active) => {
                let carried = match &configuration.components {
                    Some(list) => pinned(release, list, Some(active), &self.platforms),
                    None => release.carry_over(&store.chosen(&active.id)?, active, &self.platforms),
                };
                let carried = carried.map_err(|e| self.cannot_select(e, document))?;
                told = tell(&carried, configuration.components.as_ref(), document);
                changes.new.extend(carried.new);
                carried.chosen
            }
        };
        let selection = self.select(release, &chosen)?;
        changes
            .new
            .retain(|name| document.components.contains_key(name));
        match &active {
            None => told.extend(self.tell_first_choice(&selection, document, &changes.new)),
            Some(active) => {
                // The list was changed, or nothing needs them any more. The others were told.
                let gone = active.components.keys().filter(|name| {
                    let component = document.components.get(*name);
                    component.is_some_and(|c| c.artifact(&self.platforms).is_some())
                        && !selection.components().contains_key(*name)
                });
                told.extend(gone.map(|name| format!("Goes away: {name}")));
            }
        }
        let id = ReleaseId::new(release, &selection);
        let last = active.as_ref().and_then(|a| changes.of(&a.id));
        if let Some(failed) = last.and_then(|last| last.failed.as_ref())
            && failed.release == id
            && build == Some(document.build())
            && !accept.failed
        {
            return Err(Failure::waits(
                Reason::Components,
                format!(
                    "with the components of the configuration, {version} failed: {}. Change the list, or run 'nd-manager update' to try it again",
                    failed.reason
                ),
            ));
        }
        Ok(Change {
            id,
            release: release.clone(),
            selection,
            chosen,
            wanted,
            active,
            changes,
            is_trial: true,
            told,
        })
    }

    /// For a system without a release.
    fn first_choice(&self, release: &Release, configuration: &Configuration) -> Result<Choice> {
        let document = release.document();
        let Some(list) = &configuration.components else {
            let before = Before::read(&self.installation.places);
            if let Some(names) = before.and_then(|before| before.components()) {
                return self.choice_of_packages(release, names);
            }
            return Ok(Choice {
                chosen: detect(document, &self.platforms, is_present),
                ..Choice::default()
            });
        };
        let carried = pinned(release, list, None, &self.platforms);
        let mut carried = carried.map_err(|e| self.cannot_select(e, document))?;
        // Everything is new here.
        carried.new.clear();
        let told = tell(&carried, Some(list), document);
        Ok(Choice {
            chosen: carried.chosen,
            told,
            new: BTreeSet::new(),
        })
    }

    /// The components that the packages before this one had.
    fn choice_of_packages(&self, release: &Release, mut names: BTreeSet<String>) -> Result<Choice> {
        let document = release.document();
        let carry = |names: &BTreeSet<String>| release.carry_to_new_system(names, &self.platforms);
        let mut told = Vec::new();
        // Not all packages became components, and that must not keep a system from its Agent.
        names.retain(|name| {
            let is_known =
                !matches!(carry(&[name.clone()].into()), Err(SelectError::Unknown(_)));
            if !is_known {
                told.push(format!(
                    "Goes away: '{name}' was a package, and no component of this release takes its place"
                ));
            }
            is_known
        });
        let carried = carry(&names).map_err(|e| self.cannot_select(e, document))?;
        told.extend(tell(&carried, None, document));
        Ok(Choice {
            chosen: carried.chosen,
            told,
            new: carried.new,
        })
    }

    /// Without those that were told as new.
    fn tell_first_choice(
        &self,
        selection: &Selection,
        document: &Document,
        new: &BTreeSet<String>,
    ) -> Vec<String> {
        let mut told = vec![format!(
            "Components: {}",
            join(selection.components().keys().map(String::as_str))
        )];
        let others = document.components.iter().filter(|(name, c)| {
            !selection.components().contains_key(*name)
                && !new.contains(*name)
                && c.artifact(&self.platforms).is_some()
        });
        told.extend(others.map(|(name, c)| format!("Not installed: {name} ({})", c.description)));
        told
    }

    fn select(&self, release: &Release, chosen: &BTreeSet<String>) -> Result<Selection> {
        let selection = release.select(chosen, &self.platforms);
        selection.map_err(|e| self.cannot_select(e, release.document()))
    }

    fn cannot_select(&self, error: SelectError, document: &Document) -> Failure {
        let (code, message) = match error {
            SelectError::Unknown(_) => (
                FAILED,
                format!(
                    "{error}. It has: {}",
                    join(document.components.keys().map(String::as_str))
                ),
            ),
            SelectError::NotBuilt { .. } => (REFUSED, error.to_string()),
            SelectError::Unsupported { .. } => (
                REFUSED,
                format!(
                    "{error}, and no later one will be: this system stays on the version it has"
                ),
            ),
        };
        Failure {
            code,
            ..Failure::waits(Reason::Components, message)
        }
    }

    /// The last step of every change.
    fn activate(&self, mut store: Store, mut change: Change) -> Result<Option<Activated>> {
        let version = change.release.document().version;
        let lock = self.installation.places.lock();
        let changes = std::mem::take(&mut change.changes);
        if change.is_active() {
            store.activate(&change.id, &change.chosen, change.wanted)?;
            self.save_new(&store, changes, &change.id)?;
            say!("{version} with these components is already active");
            tell_problems(&store);
            // In case an earlier command could not tell.
            wake(&lock).map_err(Failure::failed)?;
            return Ok(None);
        }
        self.installation
            .check_policy(&change.release, Some(&change.id))
            .map_err(Failure::refused)?;

        self.installation.keep_reserve();
        let back = match &change.active {
            Some(active) if change.is_trial => {
                self.way_back(&store, active, &changes, &change.id)?
            }
            _ => None,
        };
        let active = change.active.as_ref().map(|a| &a.id);
        let mut changes = changes;
        let number = changes.add(active, change.id.clone(), back, None);
        self.save_new(&store, changes, &change.id)?;
        store.activate(&change.id, &change.chosen, change.wanted)?;
        tell_problems(&store);
        // The service may need it.
        drop(store);
        Ok(Some(Activated {
            number,
            version,
            runs: wake(&lock).map_err(Failure::failed)?,
        }))
    }

    fn save_new(&self, store: &Store, mut changes: Changes, id: &ReleaseId) -> Result<()> {
        let installed = store
            .active()?
            .filter(|active| active.id == *id)
            .map(|active| active.components);
        changes
            .new
            .retain(|name| !installed.as_ref().is_some_and(|c| c.contains_key(name)));
        self.installation
            .save(store, &changes)
            .map_err(Failure::failed)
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

    fn wait_for_outcome(&self, activated: Option<Activated>) -> Result<()> {
        let Some(Activated {
            number: change,
            version,
            runs,
        }) = activated
        else {
            return Ok(());
        };
        let (lock, file) = (
            self.installation.places.lock(),
            self.installation.places.status(),
        );
        let timing = self.installation.package.timing;
        if !runs {
            say!("{version} is active. The service does not run, and starts it the next time");
            return Ok(());
        }
        say!("Starting {version}");
        let give_up_at = Instant::now() + timing.patience;
        loop {
            // First, because the service writes its last word before it ends.
            let runs = holder(&lock).map_err(Failure::failed)?.is_some();
            let outcome = files::load::<Status>(&file).ok().and_then(|s| s.outcome);
            if let Some(outcome) = outcome.filter(|o| o.change >= change) {
                if outcome.change > change {
                    return Err(Failure::new(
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
                    Outcomes::Returned(reason) => Err(Failure::new(
                        RETURNED,
                        format!(
                            "{version} failed: {reason}. The release before is active again: see 'nd-manager status'"
                        ),
                    )),
                    Outcomes::Fails(reason) => Err(Failure::new(
                        NO_ANSWER,
                        format!(
                            "{version} is active, but fails: {reason}. See the log of the service, and 'nd-manager rollback' for the way back"
                        ),
                    )),
                };
            }
            if !runs {
                return Err(Failure::new(
                    NO_ANSWER,
                    format!(
                        "{version} is active, but the service stopped before it answered. It starts it the next time"
                    ),
                ));
            }
            if Instant::now() >= give_up_at {
                return Err(Failure::new(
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
        self.go_first()?;
        if version.is_none() && from.is_some() {
            return Err(Failure::new(USAGE, "name the version to return to"));
        }
        let configuration = self.configuration();
        let activated = match (version, from) {
            (Some(version), Some(path)) => {
                let layout = Layout::open(path)?;
                let release = self.verify_release(layout.signed_document(None)?)?;
                let found = release.document().version;
                if version != found {
                    return Err(Failure::refused(format!(
                        "this is release {found}: name that version to return to it"
                    )));
                }
                let configuration = configuration?;
                self.apply(&mut Source::File(layout), |store| {
                    self.plan_return(store, &release, &configuration)
                })?
            }
            _ => {
                let store = self.installation.open()?;
                match (self.installed_target(&store, version)?, version) {
                    (Some(id), _) => {
                        let change = self.plan_return_to(&store, id)?;
                        for line in &change.told {
                            say!("{line}");
                        }
                        self.activate(store, change)?
                    }
                    (None, None) => return Err(self.nothing_to_return_to(&store)),
                    (None, Some(version)) => {
                        let ids = store.releases()?;
                        let id = ids.into_iter().find(|id| id.version() == version);
                        if let Some(id) = id {
                            // With several choices of components, which nobody can tell apart by the version.
                            let release = store.release(&id)?;
                            drop(store);
                            let configuration = configuration?;
                            let mut source = source(None, &configuration)?;
                            let activated = self.apply(&mut source, |store| {
                                self.plan_return(store, &release, &configuration)
                            })?;
                            return self.wait_for_outcome(activated);
                        }
                        drop(store);
                        self.download_and_return(version, &configuration?)
                            .map_err(|e| Failure {
                                message: format!(
                                    "{version} is not on this system: {}{}",
                                    e.message,
                                    if version.major() < 3 {
                                        ". nd-manager cannot return to a version below 3"
                                    } else {
                                        ""
                                    }
                                ),
                                ..e
                            })?
                    }
                }
            }
        };
        self.wait_for_outcome(activated)
    }

    /// The release in the store to return to: the one with this version if there is only one, or the one before the
    /// active one.
    fn installed_target(
        &self,
        store: &Store,
        version: Option<Version>,
    ) -> Result<Option<ReleaseId>> {
        let target = store.rollback_target()?;
        let Some(version) = version else {
            return Ok(target.map(|target| target.id));
        };
        let mut known = [store.active()?, target].into_iter().flatten();
        if let Some(known) = known.find(|release| release.id.version() == version) {
            return Ok(Some(known.id));
        }
        let ids = store.releases()?;
        let mut ids = ids.into_iter().filter(|id| id.version() == version);
        let id = ids.next();
        Ok(id.filter(|_| ids.next().is_none()))
    }

    fn download_and_return(
        &self,
        version: Version,
        configuration: &Configuration,
    ) -> Result<Option<Activated>> {
        let downloads = Downloads::open(&self.installation, configuration)?;
        let (offer, first) = downloads.document(&version.to_string(), |signed| {
            self.offer(signed, |document| {
                let found = document.version;
                (found == version)
                    .then_some(())
                    .ok_or_else(|| format!("it has release {found} under the name of this one"))
            })
        })?;
        let release = offer.release()?;
        let mut source = Source::Registry {
            configuration,
            downloads: Some(downloads.into()),
            first,
            spare: 0,
        };
        self.apply(&mut source, |store| {
            self.plan_return(store, &release, configuration)
        })
    }

    /// Reads what a source has. One that has something else than what was asked for is as good as none, and the next one
    /// is asked.
    fn offer(
        &self,
        signed: SignedDocument,
        check: impl FnOnce(&Document) -> std::result::Result<(), String>,
    ) -> std::result::Result<Offer, String> {
        match self.verify_release(signed) {
            Ok(release) => {
                check(release.document())?;
                Ok(Offer::Release(Box::new(release)))
            }
            // Its signature is right.
            Err(ReleaseError::Document(
                e @ (DocumentError::UnknownFormat { .. } | DocumentError::ManagerTooOld { .. }),
            )) => Ok(Offer::TooNew(e.to_string())),
            Err(e) => Err(e.to_string()),
        }
    }

    /// To a release that is in the store.
    fn plan_return_to(&self, store: &Store, id: ReleaseId) -> Result<Change> {
        let release = store.release(&id)?;
        let chosen = store.chosen(&id)?;
        let change = self.plan_choice_of_return(store, &release, chosen, Vec::new())?;
        Ok(Change { id, ..change })
    }

    fn plan_return(
        &self,
        store: &Store,
        release: &Release,
        configuration: &Configuration,
    ) -> Result<Change> {
        let document = release.document();
        let (chosen, told) = match store.active()? {
            None => {
                let choice = self.first_choice(release, configuration)?;
                (choice.chosen, choice.told)
            }
            Some(active) => {
                let chosen = store.chosen(&active.id)?;
                let carried = release.carry_over(&chosen, &active, &self.platforms);
                let carried = carried.map_err(|e| self.cannot_select(e, document))?;
                let told = tell(&carried, None, document);
                (carried.chosen, told)
            }
        };
        self.plan_choice_of_return(store, release, chosen, told)
    }

    fn plan_choice_of_return(
        &self,
        store: &Store,
        release: &Release,
        chosen: BTreeSet<String>,
        mut told: Vec<String>,
    ) -> Result<Change> {
        let build = release.document().build();
        let active = store.active()?;
        if let Some(active) = &active
            && build > active.build
        {
            return Err(Failure::refused(format!(
                "{} is newer than the active {}: that is an update, not a rollback",
                build.version, active.build.version
            )));
        }
        let wanted = Wanted {
            channel: build.version.channel(),
            rollback: Some(build.version),
        };
        store.check(release, wanted)?;
        self.check_policy(release)?;
        let selection = self.select(release, &chosen)?;
        let mut changes = self.changes()?;
        if let Some(active) = &active {
            let names: BTreeSet<_> = selection.components().keys().collect();
            let now: BTreeSet<_> = active.components.keys().collect();
            told.extend(
                now.difference(&names)
                    .map(|name| format!("Goes away: {name}")),
            );
            told.extend(
                names
                    .difference(&now)
                    .map(|name| format!("Comes back: {name}")),
            );
            if build < active.build {
                changes.left(active.build, "an administrator returned from it".into());
            }
        }
        Ok(Change {
            id: ReleaseId::new(release, &selection),
            release: release.clone(),
            selection,
            chosen,
            wanted,
            active,
            changes,
            is_trial: false,
            told,
        })
    }

    fn nothing_to_return_to(&self, store: &Store) -> Failure {
        let versions = store.releases().unwrap_or_default();
        let versions: BTreeSet<String> =
            versions.iter().map(|id| id.version().to_string()).collect();
        Failure::refused(format!(
            "there is no earlier release that this system can return to. Installed: {}. Name another one with 'nd-manager rollback VERSION'",
            join(versions.iter().map(String::as_str))
        ))
    }

    pub fn add(&self, names: &[String], from: Option<&Path>) -> Result<()> {
        let choose = |_: &Release, _: &Installed, chosen: &mut BTreeSet<String>| {
            chosen.extend(names.iter().cloned());
            Ok(())
        };
        let tell = |_: &Release, active: &Installed, selection: &Selection| {
            let missing = selection.components().keys();
            let missing: Vec<_> = missing
                .filter(|name| !active.components.contains_key(*name))
                .map(String::as_str)
                .collect();
            if missing.is_empty() {
                return Vec::new();
            }
            vec![format!("Adds: {}", join(missing.into_iter()))]
        };
        self.change_components(from, choose, tell)
    }

    pub fn remove(&self, names: &[String], from: Option<&Path>) -> Result<()> {
        let choose = |release: &Release, active: &Installed, chosen: &mut BTreeSet<String>| {
            for name in names {
                match release.document().components.get(name) {
                    Some(component) if component.install == Install::Required => {
                        return Err(Failure::refused(format!("every system needs '{name}'")));
                    }
                    Some(_) if active.components.contains_key(name) => {}
                    _ => {
                        let installed = join(active.components.keys().map(String::as_str));
                        return Err(Failure::failed(format!(
                            "'{name}' is not installed. Installed: {installed}"
                        )));
                    }
                }
                chosen.remove(name);
            }
            Ok(())
        };
        let tell = |release: &Release, active: &Installed, selection: &Selection| {
            let (components, selected) = (&release.document().components, selection.components());
            let mut told = Vec::new();
            for name in names.iter().filter(|name| selected.contains_key(*name)) {
                let users = selected.keys();
                let users = users.filter(|user| components[*user].requires.contains(name));
                told.push(format!(
                    "'{name}' stays, because these need it: {}",
                    join(users.map(String::as_str))
                ));
            }
            let gone = active.components.keys();
            let gone = gone.filter(|name| !selected.contains_key(*name));
            let gone: Vec<_> = gone.map(String::as_str).collect();
            if !gone.is_empty() {
                told.push(format!("Goes away: {}", join(gone.into_iter())));
            }
            told
        };
        self.change_components(from, choose, tell)
    }

    /// `choose` changes what was chosen, and `tell` says what that means.
    fn change_components(
        &self,
        from: Option<&Path>,
        choose: impl Fn(&Release, &Installed, &mut BTreeSet<String>) -> Result<()>,
        tell: impl Fn(&Release, &Installed, &Selection) -> Vec<String>,
    ) -> Result<()> {
        self.go_first()?;
        let configuration = self.configuration()?;
        if configuration.components.is_some() {
            return Err(Failure::refused(format!(
                "{} lists the components: change 'components' there, then run 'nd-manager update'",
                self.installation.places.configuration().display()
            )));
        }
        let mut source = source(from, &configuration)?;
        let activated = self.apply(&mut source, |store| {
            let active = store.active()?.ok_or_else(|| {
                Failure::refused("no release is installed: run 'nd-manager update' first")
            })?;
            let release = store.release(&active.id)?;
            self.check_policy(&release)?;
            let mut chosen = store.chosen(&active.id)?;
            choose(&release, &active, &mut chosen)?;
            let selection = self.select(&release, &chosen)?;
            let told = tell(&release, &active, &selection);
            Ok(Change {
                id: ReleaseId::new(&release, &selection),
                wanted: Wanted {
                    channel: release.document().version.channel(),
                    rollback: None,
                },
                release,
                selection,
                chosen,
                active: Some(active),
                changes: self.changes()?,
                is_trial: true,
                told,
            })
        })?;
        self.wait_for_outcome(activated)
    }

    /// Compares the files of the active release with those that were installed.
    pub fn verify(&self) -> Result<()> {
        let store = self.installation.open()?;
        let active = store
            .active()?
            .ok_or_else(|| Failure::failed("no release is installed"))?;
        let version = active.build.version;
        match compare(&store, &active)? {
            0 => Ok(()),
            count => Err(Failure::failed(format!(
                "{count} files of {version} were changed. Configuration belongs into /etc/netdata, not into a release. To bring them back: nd-manager repair"
            ))),
        }
    }

    /// Makes a store usable again that says that it is damaged, and brings back the files of the active release.
    pub fn repair(&self, from: Option<&Path>) -> Result<()> {
        self.go_first()?;
        let places = &self.installation.places;
        let store = self
            .installation
            .when_free(|| Store::repair(&places.store(), self.version()))?;
        for (layout, mode) in [(places.downloads(), 0o700), (places.empty_layout(), 0o755)] {
            if layout.exists()
                && let Err(e) = make_layout(&layout, mode)
            {
                say!("{} cannot be repaired: {e}", layout.display());
            }
        }
        if let Err(e) = self.installation.changes() {
            say!("Forgets which releases are held back: {e}");
            let history = files::load(&places.history()).unwrap_or_default();
            let changes = Changes::known_from(&history);
            self.installation
                .save(&store, &changes)
                .map_err(Failure::failed)?;
        }
        let result = match store.active()? {
            Some(active) => {
                say!("{} is active", active.build.version);
                let count = compare(&store, &active)?;
                drop(store);
                match count {
                    0 => Ok(()),
                    _ => self.restore(from),
                }
            }
            None => {
                let ids = store.releases()?;
                let versions: BTreeSet<_> = ids.iter().map(|id| id.version().to_string()).collect();
                drop(store);
                Err(Failure::failed(if versions.is_empty() {
                    "no release is installed: run 'nd-manager update'".into()
                } else {
                    format!(
                        "nobody can tell any more which release was active. Installed: {}. Choose one with 'nd-manager rollback VERSION'",
                        join(versions.iter().map(String::as_str))
                    )
                }))
            }
        };
        wake(&places.lock()).map_err(Failure::failed)?;
        result
    }

    /// Installs the active release over itself.
    fn restore(&self, from: Option<&Path>) -> Result<()> {
        let configuration = self.configuration()?;
        let mut source = source(from, &configuration)?;
        let plan = |store: &Store| {
            let active = store.active()?;
            let active = active.ok_or_else(|| Failure::failed("no release is installed"))?;
            let release = store.release(&active.id)?;
            let chosen = store.chosen(&active.id)?;
            Ok(Change {
                selection: self.select(&release, &chosen)?,
                id: active.id.clone(),
                wanted: Wanted {
                    channel: release.document().version.channel(),
                    rollback: None,
                },
                release,
                chosen,
                active: Some(active),
                changes: Changes::default(),
                is_trial: false,
                told: Vec::new(),
            })
        };
        let (mut store, change) = self.prepare(&mut source, |_| true, plan)?;
        self.with_archives(&mut source, |layout| {
            store.restore(&change.release, &change.selection, layout)
        })?;
        say!(
            "The files of {} are back. The Agent still uses the old ones: restart the 'netdata' service",
            change.release.document().version
        );
        Ok(())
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
        problems.extend(active.iter().flatten().flat_map(libraries::problems));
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
                "seconds": uptime().as_secs().saturating_sub(s.since),
            }))
        });
        let channel = self.channel(&configuration);
        let news = self.news(&configuration, build, &changes, &mut problems);
        let schedule: Option<Schedule> = files::load(&places.schedule()).ok();
        let migration = Progress::of_status(places);
        // The migration installs the first release.
        let has_updates =
            configuration.updates != Updates::Off && (migration.is_none() || active.is_some());
        let schedule = schedule.filter(|_| has_updates && service.is_some());
        let next = schedule.as_ref();
        let next = next.map(|schedule| schedule.left_at(&Clock::now()).as_secs());
        let timing = &self.installation.package.timing;
        let tried = hold.zip(schedule.as_ref()).and_then(|(hold, schedule)| {
            let left = schedule.held_left_at(hold, timing, &Clock::now())?;
            // The service looks for releases at its own times.
            Some(left.as_secs().max(next.unwrap_or(0)))
        });
        let is_updating = service.as_ref().and_then(|s| s.updater.as_ref());
        let value = json!({
            "updates": {
                "on": configuration.updates != Updates::Off,
                "follow": if configuration.updates == Updates::Package { "package" } else { "channel" },
                "window": configuration.window.as_ref().map(ToString::to_string),
                "running": is_updating.is_some_and(Updater::runs),
                "next": next,
            },
            "migration": migration,
            "check": news["check"],
            "newest": news["newest"],
            "waits": news["waits"],
            "package": self.version(),
            "package_needed": active.as_ref().and_then(|a| a.needs_manager.clone()),
            "channel": channel,
            "service": service.as_ref().map(|s| json!({"pid": s.pid})),
            "running": running,
            "active": active.as_ref().map(|a| json!({"release": a.id, "version": a.build.version})),
            "trial": trial,
            "returned": failed.map(|f| json!({"from": f.release.version(), "reason": f.reason})),
            "held": hold.map(|h| json!({"version": h.version, "reason": h.reason, "failures": h.failures, "next": tried})),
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

    /// What the looks for new releases found, as far as it still matters.
    fn news(
        &self,
        configuration: &Configuration,
        active: Option<Build>,
        changes: &Changes,
        problems: &mut Vec<String>,
    ) -> Value {
        let channel = self.channel(configuration);
        let checks: Checks = files::load(&self.installation.places.checks()).unwrap_or_else(|e| {
            problems.push(e);
            Checks::default()
        });
        let ago = |time: u64| checks::now().saturating_sub(time);
        let waits = checks.waits.as_ref().filter(|waits| {
            let is_new = waits.release.is_none_or(|(version, created)| {
                version.channel() == channel
                    && active.is_none_or(|a| {
                        let build = Build { version, created };
                        // Other components of the same release can wait too.
                        a < build || a == build && waits.reason == Reason::Components
                    })
            });
            is_new
                && match waits.reason {
                    Reason::Package => waits.package == self.version(),
                    Reason::Held => changes.hold.is_some(),
                    _ => true,
                }
        });
        let newest = checks.newest.as_ref().map(Newest::build);
        let newest = newest.into_iter().chain(active);
        let newest = newest.filter(|b| b.version.channel() == channel).max();
        // A package can be as old as its administrator wants.
        if let Some(newest) = newest
            && configuration.updates != Updates::Package
            && ago(newest.created) > checks::most_days(channel) * 24 * 3600
        {
            problems.push(format!(
                "this system knows no release after {}, which is {} old: its sources may be old copies, or cannot be reached. See 'nd-manager check'",
                newest.version,
                duration(Duration::from_secs(ago(newest.created)))
            ));
        }
        json!({
            "check": checks.last.as_ref().map(|last| json!({
                "seconds": ago(last.at),
                "error": last.error,
                "failures": checks.failures,
                "success": checks.success.map(ago),
            })),
            "newest": newest.map(|b| json!({"version": b.version, "seconds": ago(b.created)})),
            "waits": waits.map(|waits| json!({
                "version": waits.release.map(|(version, _)| version),
                "reason": waits.reason,
                "text": waits.text,
            })),
        })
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

/// A look for a new release, and what follows from it. Whatever happens, the record tells.
struct Session<'a> {
    commands: &'a Commands<'a>,
    configuration: &'a Configuration,
    source: Source<'a>,
    checks: Checks,
    /// The release that the source has.
    found: Option<(Version, u64)>,
}

impl<'a> Session<'a> {
    fn open(commands: &'a Commands<'a>, configuration: &'a Configuration) -> Result<Self> {
        let installation = &commands.installation;
        // Before the record is read, because whoever has the downloads writes it.
        let downloads = Downloads::open(installation, configuration);
        let mut checks: Checks = files::load(&installation.places.checks()).unwrap_or_else(|e| {
            // It is only for people.
            crate::log(&e);
            Checks::default()
        });
        match downloads {
            Ok(downloads) => Ok(Session {
                commands,
                configuration,
                source: Source::Registry {
                    configuration,
                    downloads: Some(downloads.into()),
                    first: 0,
                    spare: 0,
                },
                checks,
                found: None,
            }),
            Err(e) => {
                if e.code != BUSY {
                    checks.ended(Err(e.message.clone()));
                    save(&installation.places, &checks);
                }
                Err(e)
            }
        }
    }

    /// The active release, if the configuration wants that of the package and it is a later one already.
    fn is_ahead(&self) -> Result<Option<Version>> {
        if self.configuration.updates != Updates::Package {
            return Ok(None);
        }
        let package = self.commands.version();
        let active = self.commands.installation.active();
        let active = active.map_err(Failure::failed)?.map(|a| a.build.version);
        Ok(active.filter(|v| v.channel() == package.channel() && *v > package))
    }

    /// The release that the first source has which has one.
    fn release(&mut self) -> Result<Release> {
        let commands = self.commands;
        let Source::Registry {
            downloads: Some(downloads),
            first,
            ..
        } = &mut self.source
        else {
            unreachable!("a session downloads");
        };
        let channel = commands.channel(self.configuration);
        let active = commands.installation.active().map_err(Failure::failed)?;
        let active = active
            .map(|a| a.build)
            .filter(|b| b.version.channel() == channel);
        let package = (self.configuration.updates == Updates::Package).then(|| commands.version());
        let tag = package.map_or(channel.to_string(), |version| version.to_string());
        let (offer, source) = downloads.document(&tag, |signed| {
            commands.offer(signed, |document| {
                let found = document.version;
                if document.channel != channel {
                    return Err(format!("it has {found} there, which is of another channel"));
                }
                if package.is_some_and(|version| version != found) {
                    return Err(format!("it has release {found} under the name of this one"));
                }
                match active.filter(|active| document.build() < *active) {
                    Some(active) => Err(format!(
                        "it has only {found}, and {} is active: it may be an old copy",
                        active.version
                    )),
                    None => Ok(()),
                }
            })
        })?;
        *first = source;
        let release = offer.release()?;
        let build = release.document().build();
        self.checks.see(build);
        self.found = Some((build.version, build.created));
        Ok(release)
    }

    /// With a window, nothing is installed once that has closed.
    fn update(&mut self, accept: Accept, window: Option<&Window>) -> Result<Option<Activated>> {
        if let Some(version) = self.is_ahead()? {
            say!(
                "{version} is active, which is newer than the package: 'updates: package' keeps it"
            );
            return Ok(None);
        }
        let release = self.release()?;
        let (commands, configuration) = (self.commands, self.configuration);
        let plan = |store: &Store| commands.plan_update(store, &release, configuration, accept);
        let needs_archives = |change: &Change| !change.is_active();
        let (store, change) = commands.prepare(&mut self.source, needs_archives, plan)?;
        // A first installation disturbs nobody.
        let has_closed = window.is_some_and(|w| w.left(LocalTime::now()).is_none());
        if has_closed && change.active.is_some() && !change.is_active() {
            return Err(Failure::waits(
                Reason::Window,
                format!(
                    "release {} was downloaded, and is installed when the window for updates opens again",
                    release.document().version
                ),
            ));
        }
        commands.install(&mut self.source, store, change)
    }

    /// Returns the version of the active release if that is the newest.
    fn look(&mut self) -> Result<Version> {
        if let Some(version) = self.is_ahead()? {
            return Ok(version);
        }
        let release = self.release()?;
        let commands = self.commands;
        let store = commands.installation.open()?;
        let accept = Accept::default();
        let change = commands.plan_update(&store, &release, self.configuration, accept)?;
        let version = release.document().version;
        if change.is_active() {
            return Ok(version);
        }
        for line in &change.told {
            say!("{line}");
        }
        Err(Failure::waits(
            Reason::Command,
            format!("{version} is available: nd-manager update"),
        ))
    }

    /// Removes the archives, unless the next attempt goes on with them.
    fn clear<T>(&mut self, result: &Result<T>) {
        let is_over = match result {
            Ok(_) => true,
            Err(e) => e.waits.is_some_and(|reason| reason != Reason::Window),
        };
        if let Source::Registry {
            downloads: Some(downloads),
            ..
        } = &mut self.source
            && is_over
        {
            downloads.clear();
        }
    }

    fn end<T>(mut self, result: &Result<T>) {
        // A mere look does not ask for the window, and says nothing new about a release that waits for it.
        let before = self.checks.waits.clone();
        let before = before.filter(|w| w.reason == Reason::Window && w.release == self.found);
        let waits = match result {
            Ok(_) => Ok(None),
            Err(Failure {
                waits: Some(Reason::Command),
                ..
            }) if before.is_some() => Ok(before),
            Err(Failure {
                waits: Some(reason),
                message,
                ..
            }) => Ok(Some(Waits {
                release: self.found,
                package: self.commands.version(),
                reason: *reason,
                text: message.clone(),
            })),
            Err(e) => Err(e.message.clone()),
        };
        self.checks.ended(waits);
        save(&self.commands.installation.places, &self.checks);
    }
}

fn save(places: &Places, checks: &Checks) {
    if let Err(e) = files::save(&places.checks(), checks) {
        crate::log(&e);
    }
}

impl Offer {
    fn release(self) -> Result<Release> {
        match self {
            Offer::Release(release) => Ok(*release),
            Offer::TooNew(reason) => Err(Failure::waits(Reason::Package, reason)),
        }
    }
}

fn source<'a>(from: Option<&Path>, configuration: &'a Configuration) -> Result<Source<'a>> {
    Ok(match from {
        Some(path) => Source::File(Layout::open(path)?),
        None => Source::Registry {
            configuration,
            downloads: None,
            first: 0,
            spare: 0,
        },
    })
}

fn tell(
    carried: &CarriedOver,
    list: Option<&BTreeSet<String>>,
    document: &Document,
) -> Vec<String> {
    let mut told: Vec<_> = carried
        .dropped
        .iter()
        .map(|loss| format!("Goes away: {loss}"))
        .collect();
    let unknown = list.into_iter().flatten();
    let unknown = unknown.filter(|name| !document.components.contains_key(*name));
    told.extend(unknown.map(|name| {
        format!(
            "The configuration lists '{name}', which this release does not have: correct the list"
        )
    }));
    told.extend(carried.new.iter().map(|name| {
        let description = &document.components[name].description;
        format!("New, not installed: {name} ({description})")
    }));
    told
}

/// That a plugin cannot start is no reason to refuse a release: the Agent works without it.
fn tell_problems(store: &Store) {
    for problem in store
        .active()
        .iter()
        .flatten()
        .flat_map(libraries::problems)
    {
        say!("{problem}");
    }
}

/// Tells which files of a release were changed. Returns how many.
fn compare(store: &Store, release: &Installed) -> Result<usize> {
    let changes = store.verify(&release.id)?;
    if changes.is_empty() {
        let version = release.build.version;
        say!("All files of {version} are as they were installed");
    }
    for change in &changes {
        say!("{change}");
    }
    Ok(changes.len())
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
    let time = |value: &Value| duration(Duration::from_secs(value.as_u64().unwrap_or(0)));
    let often = |count: &Value| match count.as_u64() {
        Some(1) => "once".to_owned(),
        _ => format!("{count} times"),
    };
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
    if let Value::Object(migration) = &status["migration"] {
        let mut line = format!(
            "from {}, not complete: {}",
            text(&migration["from"]),
            text(&migration["step"])
        );
        if let Some(error) = migration["error"].as_str() {
            line += &format!(". The last attempt failed: {error}");
        }
        lines.push(("Migration", line));
        if let Some(other) = migration["beside"].as_str() {
            lines.push((
                "Not in use",
                format!("{other}: nothing of it is taken over"),
            ));
        }
        if let Some(back) = migration["back"].as_str() {
            lines.push(("The way back", back.to_owned()));
        }
    }
    if let Value::Object(trial) = &status["trial"] {
        let mut line = match &trial["returns_to"] {
            Value::Null => "until it has run for a while".to_owned(),
            back => format!("nd-manager returns to {} if it fails", text(back)),
        };
        if let Some(reason) = trial["reason"].as_str() {
            line += &format!(". It failed {}: {reason}", often(&trial["failures"]));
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
        let until = match (&hold["failures"], &hold["next"]) {
            (Value::Number(n), _) if n.as_u64() == Some(0) => ". It waits for a newer one".into(),
            (_, Value::Null) => String::new(),
            (_, next) => format!(". It is tried again in {}", time(next)),
        };
        lines.push(("Held back", format!("{version} and older: {reason}{until}")));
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
    let updates = &status["updates"];
    let mut line = match (&updates["on"], &updates["running"], &updates["next"]) {
        _ if !status["migration"].is_null() && status["active"].is_null() => {
            "after the migration".to_owned()
        }
        (_, Value::Bool(true), _) => "one is running now".to_owned(),
        (Value::Bool(false), ..) => "off: run 'nd-manager update'".into(),
        (_, _, Value::Null) => "on, but only while the service runs".into(),
        (_, _, Value::Number(n)) if n.as_u64() == Some(0) => "on, the next one is due".into(),
        (_, _, next) => format!("on, the next one in {}", time(next)),
    };
    if updates["on"] == true && updates["follow"] == "package" {
        line += ". Only to the release with the version of the package";
    }
    if let Some(window) = updates["window"].as_str() {
        line += &format!(". Only {window}");
    }
    lines.push(("Updates", line));
    if let Value::Object(check) = &status["check"] {
        let mut line = format!("{} ago", time(&check["seconds"]));
        if let Some(error) = check["error"].as_str() {
            line += &match &check["success"] {
                Value::Null => format!(", failed {}", often(&check["failures"])),
                success => format!(
                    ", failed {} since {} ago",
                    often(&check["failures"]),
                    time(success)
                ),
            };
            line += &format!(": {error}");
        }
        lines.push(("Last look", line));
    }
    if let Value::Object(newest) = &status["newest"] {
        let (version, age) = (text(&newest["version"]), time(&newest["seconds"]));
        lines.push(("Newest release", format!("{version}, {age} old")));
    }
    if let Value::Object(waits) = &status["waits"] {
        let release = waits["version"].as_str().unwrap_or("a new release");
        lines.push(("Waiting", format!("{release}: {}", text(&waits["text"]))));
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
