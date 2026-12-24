// SPDX-License-Identifier: GPL-3.0-or-later

//! The service: runs the Agent of the active release, and changes to another one without ending itself.
//!
//! It looks at the store when it starts, on SIGHUP, and now and then. A release that a command activated is on trial at
//! first: see [`History`]. The service writes what it learns before it acts on it, so it goes on in the same place after
//! a crash or a loss of power.

use crate::configuration::{self, Configuration};
use crate::files;
use crate::history::{Back, Change, Changes, History, Verdict};
use crate::installation::{Installation, Way};
use crate::launcher::{Launcher, Order, Root, Round, Seen, Signals, Watcher};
use crate::migrate::{Before, Earlier, unused};
use crate::orphans::{adopt_orphans, children};
use crate::policy::{Policy, Program};
use crate::proto::Request;
use crate::schedule::Need;
use crate::service::Service;
use crate::service_lock::ServiceLock;
use crate::setup::{account, configure_with, exit_code, prepare_process};
use crate::status::{Outcome, Outcomes, Status, process_started, uptime};
use crate::updates::Updates;
use crate::{log, settings, state};
use nd_release::{Installed, StoreError};
use std::collections::BTreeMap;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = "netdata";

/// The question whether the Agent works. It goes to the socket for commands, which needs neither the API nor its port.
/// The answer is an exit code: 0 for ready, 1 for an Agent that is still starting. No policy can have an entry with
/// such a name, so nobody else can start it.
const PING: &str = "netdatacli ping";
const PING_ENTRY: &str = r#"{"programs":{"netdatacli":{"path":"usr/sbin/netdatacli","user":"netdata","service_env":true,
    "max_args":1,"max_running":2}}}"#;

/// Of the Agent, if nobody named another one.
pub const USER: &str = "netdata";

/// How much longer than the one before an Agent may take to start.
const SLOWER: u32 = 3;

pub struct Options {
    /// Comes before the one in the configuration.
    pub user: Option<String>,
    /// The arguments of the Agent.
    pub agent: Vec<String>,
}

/// Runs until a signal asks to stop or the Agent ends for good. Returns the exit code.
pub fn run(installation: Installation, options: Options) -> Result<i32, String> {
    let signals = Signals::take().map_err(|e| e.to_string())?;
    let installation = Installation {
        places: installation.places.prepare()?,
        ..installation
    };
    let _lock = ServiceLock::take(&installation.places.lock())?;
    prepare_process().map_err(|e| e.to_string())?;
    // An update can leave some before there is an Agent.
    adopt_orphans().map_err(|e| format!("cannot adopt orphans: {e}"))?;
    let service = Service::from_env(|name| std::env::var_os(name))
        .map_err(|e| format!("cannot reach the service manager: {e}"))?;
    let history = files::load(&installation.places.history()).unwrap_or_else(|e| {
        log(&e);
        History::default()
    });
    let pid = std::process::id();
    let started = |pid| process_started(pid as u32).map(|started| (pid, started));
    let keeper = Keeper {
        earlier: None,
        foreign: children().into_iter().filter_map(started).collect(),
        delayed: None,
        has_started: false,
        updates: Updates::new(&installation),
        first: None,
        status: Status {
            pid,
            process_started: process_started(pid).unwrap_or(0),
            ..Status::default()
        },
        installation,
        options,
        signals: Arc::new(signals),
        service,
        history,
        shown: None,
        cleaner: None,
        clean_at: Instant::now(),
    };
    keeper.run()
}

struct Keeper<'a> {
    installation: Installation<'a>,
    options: Options,
    signals: Arc<Signals>,
    service: Service,
    history: History,
    status: Status,
    /// What the status file says.
    shown: Option<Status>,
    /// Removes releases that nobody needs, which can take long.
    cleaner: Option<JoinHandle<Result<(), StoreError>>>,
    clean_at: Instant,
    updates: Updates,
    /// The Agent of a static installation, for as long as its state is not copied.
    earlier: Option<Earlier>,
    /// Whether no release is installed, if that is known.
    first: Option<bool>,
    /// The children that this process had when it started, and when they started.
    foreign: Vec<(libc::pid_t, u64)>,
    /// Why the service cannot return to the release before now.
    delayed: Option<String>,
    /// Whether this process has started an Agent.
    has_started: bool,
}

/// Why the Agent does not run any more.
enum End {
    /// Somebody asked for it.
    Stopped(i32),
    /// Another release is active.
    Replaced,
    /// It did not answer, and the release before does better.
    Silent(Back, String),
    Failed {
        reason: String,
        code: i32,
        answered: bool,
    },
    /// The manager cannot go on.
    Broken(String),
}

impl Keeper<'_> {
    fn run(mut self) -> Result<i32, String> {
        let mut until = Instant::now();
        loop {
            if self.idle(until)?.stop {
                return Ok(self.stop(0));
            }
            until = Instant::now();
            // Without it, the Agent would begin with a new identity.
            let before = Before::read(&self.installation.places);
            if before.as_ref().is_some_and(Before::has_state_to_copy) {
                self.first = Some(true);
                self.earlier.get_or_insert_default();
                until = self.wait(
                    "waits for the migration, which copies the state of the static installation",
                );
                continue;
            }
            self.earlier = None;
            let active = self.installation.active();
            self.first = active.as_ref().ok().map(Option::is_none);
            let active = match active {
                Ok(Some(active)) => active,
                Ok(None) if before.is_some() => {
                    until = self.wait("waits for the migration, which installs the first release");
                    continue;
                }
                Ok(None) => {
                    let configuration =
                        Configuration::load(&self.installation.places.configuration());
                    until = self.wait(match configuration {
                        Ok(configuration)
                            if configuration.updates != configuration::Updates::Off =>
                        {
                            "no release is installed yet: the service downloads one"
                        }
                        _ => "no release is installed: run 'nd-manager update'",
                    });
                    continue;
                }
                Err(e) => {
                    until = self.wait(&format!("the active release cannot be read: {e}"));
                    continue;
                }
            };
            // It says nothing about the release, and an administrator can solve it at any time. A directory service may start
            // later than this.
            if let Err(e) = self.settle() {
                // Somebody has replaced a file since this service started. Its next start is outside of the sandbox.
                let can_help = self.has_started && self.service.is_managed();
                if can_help && settings::are_read_only() && !self.updates.is_near() {
                    log(&format!(
                        "{e}. The service ends, so that its next start can do it"
                    ));
                    return Ok(self.stop(1));
                }
                until = self.wait(&e);
                continue;
            }
            let changes = self.changes();
            let change = changes.of(&active.id);
            if self.history.start(&active.id, change) {
                let reason = "the system or nd-manager ended while it ran".to_owned();
                log(&format!("{}: {reason}", active.id));
                let verdict = self.history.ended(reason.clone(), true);
                if let Verdict::Return(back) = verdict
                    && self.go_back(&active, &back, &reason) == Way::Taken
                {
                    continue;
                }
                self.history.start(&active.id, change);
            }
            self.save();
            self.announce(&active, change);
            match self.attend(&active) {
                End::Stopped(code) => return Ok(self.stop(code)),
                End::Broken(e) => return Err(e),
                End::Replaced => {
                    self.delayed = None;
                    self.history.stopped();
                    self.save();
                }
                End::Silent(back, reason) => {
                    self.history.stopped();
                    if let Way::Closed(e) = self.go_back(&active, &back, &reason) {
                        self.conclude(Outcomes::Fails(no_way_back(&reason, &e)));
                    }
                    self.save();
                }
                End::Failed {
                    mut reason,
                    code,
                    answered,
                } => {
                    log(&format!("{} failed: {reason}", active.id));
                    let mut verdict = self.history.ended(reason.clone(), answered);
                    if let Verdict::Return(back) = &verdict {
                        match self.go_back(&active, back, &reason) {
                            Way::Taken => continue,
                            Way::Later(_) => verdict = Verdict::Again,
                            Way::Closed(e) => {
                                reason = no_way_back(&reason, &e);
                                verdict = Verdict::Accept;
                            }
                        }
                    }
                    self.save();
                    self.status.release = None;
                    if verdict == Verdict::Accept {
                        self.conclude(Outcomes::Fails(reason.clone()));
                        self.status.problem = Some(reason.clone());
                        // In case one is due now.
                        self.update(None);
                        if !self.updates.is_near() {
                            // The service manager knows how to go on, as with any service.
                            return Ok(self.stop(code));
                        }
                        // The end of this process would be that of the update, which may bring the release that works.
                        self.service.ready();
                        self.status.problem =
                            Some(format!("{reason}; it is started again during an update"));
                        self.show();
                        let pause = self.installation.package.timing.restart;
                        if self.idle(Instant::now() + pause)?.stop {
                            return Ok(self.stop(0));
                        }
                        continue;
                    }
                    let delayed = self.delayed.iter().map(|d| format!(". {d}"));
                    let delayed: String = delayed.collect();
                    self.status.problem =
                        Some(format!("{reason}; it is started again soon{delayed}"));
                    self.show();
                    let pause = self.installation.package.timing.pause;
                    if self.idle(Instant::now() + pause)?.stop {
                        return Ok(self.stop(code));
                    }
                }
            }
        }
    }

    /// The service is ready without a release too, because nothing that needs the unit should wait for one. Returns when
    /// to look again if no signal comes.
    fn wait(&mut self, problem: &str) -> Instant {
        if self.status.problem.as_deref() != Some(problem) {
            log(problem);
            self.service.ready();
        }
        self.status.release = None;
        self.status.problem = Some(problem.to_owned());
        self.show();
        Instant::now() + self.installation.package.timing.look
    }

    /// Starts an update if one is due. Returns when to ask again.
    fn update(&mut self, launcher: Option<&Launcher>) -> Instant {
        let need = match self.first {
            Some(true) => Some(Need::First),
            Some(false) if self.history.is_stuck() => Some(Need::Fix),
            // Whether the release works comes first.
            Some(false) if self.history.trial().is_none() => Some(Need::Newer),
            _ => None,
        };
        let pending = Before::exists(&self.installation.places);
        self.updates.migration = pending.then_some(self.status.answers);
        let spare = |pid| {
            if let Some(launcher) = launcher {
                launcher.spare(pid);
            }
        };
        let next = self
            .updates
            .tend(&self.installation, need, spare, Instant::now());
        if self.status.updater.as_ref() != self.updates.process() {
            self.status.updater = self.updates.process().cloned();
            self.show();
        }
        next
    }

    /// Waits for a signal that means something, or until then. Nothing of a release runs.
    fn idle(&mut self, until: Instant) -> Result<Seen, String> {
        loop {
            let seen = self.signals.look().map_err(|e| e.to_string())?;
            let now = Instant::now();
            if seen.stop || seen.hangup || now >= until {
                return Ok(seen);
            }
            reap_all();
            let earlier = self.earlier.as_mut();
            let earlier_at = earlier.map(|earlier| earlier.tend(&self.installation, now));
            let update_at = self.update(None);
            let next = self.service.alive(now);
            let next = next.into_iter().chain(earlier_at);
            let next = next.chain([until, update_at]).min();
            self.signals.wait(next).map_err(|e| e.to_string())?;
        }
    }

    fn stop(&mut self, code: i32) -> i32 {
        self.service.stopping();
        self.updates.stop(&self.installation);
        if let Some(mut earlier) = self.earlier.take() {
            earlier.stop(self.installation.package.timing.stop);
        }
        self.status.updater = None;
        // After a failure nothing changes here.
        self.history.stopped();
        self.save();
        self.status.release = None;
        self.status.answers = false;
        self.show();
        code
    }

    fn changes(&self) -> Changes {
        self.installation.changes().unwrap_or_else(|e| {
            log(&e);
            Changes::default()
        })
    }

    /// Not running is worse than forgetting how it went.
    fn save(&self) {
        if let Err(e) = files::save(&self.installation.places.history(), &self.history) {
            log(&e);
        }
    }

    fn show(&mut self) {
        if self.shown.as_ref() == Some(&self.status) {
            return;
        }
        match files::save(&self.installation.places.status(), &self.status) {
            Ok(()) => self.shown = Some(self.status.clone()),
            Err(e) => log(&e),
        }
    }

    /// Before a release starts.
    fn announce(&mut self, active: &Installed, change: Option<&Change>) {
        log(&format!("starting release {}", active.id));
        if let Some(needed) = &active.needs_manager {
            log(&format!(
                "release {} asks for version {needed} of the 'netdata' package: update the package",
                active.id
            ));
        }
        self.status = Status {
            pid: self.status.pid,
            process_started: self.status.process_started,
            release: Some(active.id.clone()),
            answers: false,
            since: uptime().as_secs(),
            problem: self.delayed.clone(),
            outcome: self.status.outcome.take(),
            updater: self.status.updater.take(),
        };
        let number = change.map_or(0, |c| c.number);
        if let Some(failed) = change.and_then(|c| c.failed.as_ref()) {
            self.status.outcome = Some(Outcome {
                change: failed.change,
                result: Outcomes::Returned(failed.reason.clone()),
            });
        } else if self
            .status
            .outcome
            .as_ref()
            .is_some_and(|o| o.change != number)
        {
            self.status.outcome = None;
        }
        self.show();
    }

    /// Notes what became of the change that activated the release. That of a return is known already.
    fn conclude(&mut self, result: Outcomes) {
        let Some(change) = self.history.now.as_ref().map(|now| now.change) else {
            return;
        };
        if !matches!(&self.status.outcome, Some(o) if matches!(o.result, Outcomes::Returned(_))) {
            self.status.outcome = Some(Outcome { change, result });
        }
    }

    fn go_back(&mut self, from: &Installed, back: &Back, reason: &str) -> Way {
        log(&format!("returning to release {}", back.release));
        let change = self.history.now.as_ref().map_or(0, |now| now.change);
        let installation = &self.installation;
        let way = patiently(&mut self.service, || {
            installation.go_back(from, change, back, reason)
        });
        let way = way.unwrap_or_else(|| Way::Later("an error in nd-manager".into()));
        self.delayed = None;
        match &way {
            Way::Taken => {}
            Way::Later(e) => {
                log(&format!("cannot return now: {e}"));
                let version = back.release.version();
                self.delayed = Some(format!("The service cannot return to {version} now: {e}"));
            }
            Way::Closed(e) => {
                log(&format!("cannot return: {e}"));
                self.history.no_way_back();
            }
        }
        way
    }

    /// Runs the Agent of a release until it ends or has to.
    fn attend(&mut self, active: &Installed) -> End {
        let (mut launcher, agent) = match self.start(active) {
            Ok(started) => started,
            Err(reason) => {
                return End::Failed {
                    reason,
                    code: 1,
                    answered: false,
                };
            }
        };
        let mut service = std::mem::take(&mut self.service);
        let now = Instant::now();
        let mut watch = Watch {
            link: self.link(),
            look_at: now + self.installation.package.timing.look,
            keeper: self,
            active,
            started: now,
            heard: now,
            answered: None,
            is_settled: false,
            question: None,
            ask_at: now,
            decision: None,
        };
        let ended = launcher.watch(agent, &mut service, &mut watch);
        let (decision, answered) = (watch.decision, watch.answered.is_some());
        self.service = service;
        let ended = match ended {
            Ok(ended) => ended,
            Err(e) => return End::Broken(format!("cannot watch the Agent: {e}")),
        };
        match launcher.end_leftovers() {
            Ok(0) => {}
            Ok(count) => log(&format!(
                "{count} processes that the Agent left behind do not end, or start others all the time: they can disturb the next Agent. Look for processes of the user '{}'",
                self.user()
            )),
            Err(e) => log(&format!("cannot end what the Agent left behind: {e}")),
        }
        let code = exit_code(ended.wait_status);
        if ended.stopped {
            return End::Stopped(code);
        }
        if let Some(decision) = decision {
            return decision;
        }
        if ended.wait_status == 0 && answered {
            // Somebody asked the Agent itself.
            return End::Stopped(0);
        }
        let how = if libc::WIFSIGNALED(ended.wait_status) {
            format!("signal {}", libc::WTERMSIG(ended.wait_status))
        } else {
            format!("exit code {code}")
        };
        End::Failed {
            reason: format!(
                "the Agent ended after {} with {how}",
                duration(now.elapsed())
            ),
            code,
            answered,
        }
    }

    fn start(&mut self, active: &Installed) -> Result<(Launcher, Root), String> {
        files::check_executable(&self.installation.places.store())?;
        // The files of the release have the same one, but this one was signed.
        let mut policy = Policy::from_json(active.policy.get())
            .map_err(|e| format!("the policy of release {}: {e}", active.id))?;
        policy.programs.insert(PING.into(), ping());
        let config = configure_with(policy, &active.tree, &self.user())?;
        let arguments = &self.options.agent;
        patiently(&mut self.service, || {
            state::prepare(&config.env, &config.netdata);
            let named = settings::directories(arguments, &config.netdata);
            state::prepare(&named, &config.netdata);
        });
        let (stdin, stdout, stderr) = (std::io::stdin(), std::io::stdout(), std::io::stderr());
        let stdio = [
            stdin.as_fd().try_clone_to_owned(),
            stdout.as_fd().try_clone_to_owned(),
            stderr.as_fd().try_clone_to_owned(),
        ];
        let [Ok(stdin), Ok(stdout), Ok(stderr)] = stdio else {
            return Err("standard input, output and error must be open".into());
        };
        // One that has ended may have left its number to somebody else.
        let foreign = self.foreign.iter();
        let foreign = foreign.filter(|(pid, start)| process_started(*pid as u32) == Some(*start));
        let foreign = foreign.map(|(pid, _)| *pid);
        let updater = self.updates.process().filter(|p| p.runs());
        let updater = updater.map(|p| p.pid as libc::pid_t);
        let foreign = foreign.chain(updater).collect();
        let mut launcher = Launcher::with_signals(config, self.signals.clone(), foreign)?;
        let request = Request {
            program: AGENT.into(),
            args: self.options.agent.clone(),
            env: BTreeMap::new(),
        };
        let agent = launcher.start(&request, [stdin, stdout, stderr])?;
        // From here on, a static installation does not have the last state any more.
        if let Err(e) = unused::forget(&self.installation.places) {
            log(&e);
        }
        self.has_started = true;
        Ok((launcher, agent))
    }

    fn settle(&self) -> Result<(), String> {
        let user = self.options.user.as_deref();
        settle(&self.installation.places, user, &self.options.agent)
    }

    fn user(&self) -> String {
        user(&self.installation.places, self.options.user.as_deref())
    }

    /// Cheap to read, and changes with the active release.
    fn link(&self) -> Option<PathBuf> {
        std::fs::read_link(self.installation.places.store().join("current")).ok()
    }

    /// Removes the releases that nobody needs. Returns when to look again.
    fn clean(&mut self, active: &Installed, now: Instant) -> Option<Instant> {
        if let Some(cleaner) = self.cleaner.take_if(|c| c.is_finished()) {
            match cleaner.join() {
                Ok(Ok(())) => {
                    self.history.prune = false;
                    self.save();
                }
                other => {
                    let error = other.map_or("an error in nd-manager".into(), |e| {
                        e.err().map(|e| e.to_string()).unwrap_or_default()
                    });
                    log(&format!("cannot remove old releases now: {error}"));
                    self.clean_at = now + self.installation.package.timing.silence;
                }
            }
        }
        if self.cleaner.is_some() {
            return Some(now + Duration::from_secs(1));
        }
        // The release to return to must stay.
        if !self.history.prune || self.history.trial().is_some() {
            return None;
        }
        if now >= self.clean_at {
            let store = self.installation.places.store();
            let (version, in_use) = (self.installation.package.version, active.id.clone());
            self.cleaner = Some(std::thread::spawn(move || {
                nd_release::Store::open(&store, version)?.prune(&[in_use])
            }));
            return Some(now + Duration::from_secs(1));
        }
        Some(self.clean_at)
    }
}

fn ping() -> Program {
    let policy = Policy::from_json(PING_ENTRY).expect("the entry is valid");
    let mut programs = policy.programs.into_values();
    programs.next().expect("there is one")
}

/// Of the Agent. The argument is what the command line says.
fn user(places: &files::Places, named: Option<&str>) -> String {
    let user = named.map(String::from);
    user.or_else(|| Configuration::user(&places.configuration()))
        .unwrap_or_else(|| USER.into())
}

/// Lets the user of the Agent read its settings, or says why it cannot.
pub fn settle(places: &files::Places, named: Option<&str>, agent: &[String]) -> Result<(), String> {
    let (account, _) = account(&user(places, named))
        .map_err(|e| format!("the Agent has no user to run as: {e}"))?;
    settings::settle(agent, &account)
}

/// Longer than this, nobody waits for the start of the service. The service manager would end it after 90 seconds.
const SLOW: Duration = Duration::from_secs(30);

/// Does something that can take long on a slow disk, while the service manager hears that all is well. None if it failed in
/// a way that nobody thought of.
fn patiently<T: Send>(service: &mut Service, work: impl FnOnce() -> T + Send) -> Option<T> {
    let start = Instant::now();
    let mut is_slow = false;
    std::thread::scope(|scope| {
        let work = scope.spawn(work);
        while !work.is_finished() {
            if !is_slow && start.elapsed() >= SLOW {
                is_slow = true;
                service.ready();
            }
            service.alive(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        work.join().ok()
    })
}

/// Watches one Agent.
struct Watch<'k, 'a> {
    keeper: &'k mut Keeper<'a>,
    active: &'k Installed,
    link: Option<PathBuf>,
    look_at: Instant,
    started: Instant,
    /// When it last answered anything.
    heard: Instant,
    /// When it first said that it is ready.
    answered: Option<Instant>,
    /// It does not answer, and that is accepted.
    is_settled: bool,
    question: Option<Root>,
    ask_at: Instant,
    decision: Option<End>,
}

impl Watcher for Watch<'_, '_> {
    fn look(&mut self, launcher: &Launcher, round: &Round) -> Order {
        let timing = self.keeper.installation.package.timing;
        let now = Instant::now();
        if round.hangup || now >= self.look_at {
            self.look_at = now + timing.look;
            self.look_at_store(round.hangup);
            self.keeper.installation.keep_reserve();
        }
        for (program, status) in &round.exits {
            if self.question == Some(*program) {
                self.question = None;
                let often = self.answered.is_none() && now - self.started < timing.ask * 30;
                self.ask_at = now + timing.ask * if often { 1 } else { 10 };
                self.hear(exit_code(*status), now);
            }
        }
        // Otherwise nobody asks, and silence means nothing.
        let asks = self.is_curious();
        if asks && self.decision.is_none() {
            self.judge(now);
        }
        if self.decision.is_some() {
            return Order::StopWithin(timing.stop);
        }
        if asks && self.question.is_none() && now >= self.ask_at {
            let request = Request {
                program: PING.into(),
                args: vec!["ping".into()],
                env: BTreeMap::new(),
            };
            match launcher.ask(&request, timing.answer) {
                Ok(question) => self.question = Some(question),
                Err(e) => {
                    log(&format!("cannot ask the Agent whether it is ready: {e}"));
                    self.ask_at = now + timing.ask * 10;
                }
            }
        }
        let clean_at = self.keeper.clean(self.active, now);
        let mut next = vec![self.look_at, self.keeper.update(Some(launcher))];
        next.extend(clean_at);
        if asks {
            next.extend(self.question.is_none().then_some(self.ask_at));
            next.push(self.silent_at());
        }
        Order::Go(next.into_iter().min())
    }

    /// If the Agent takes too long to stop, this process is killed too. That says nothing about the release.
    fn stopping(&mut self) {
        self.keeper.history.stopped();
        self.keeper.save();
    }
}

impl Watch<'_, '_> {
    fn is_curious(&self) -> bool {
        let now = self.keeper.history.now.as_ref();
        self.answered.is_none() || now.is_some_and(|now| now.trial.is_some() || now.failures > 0)
    }

    fn look_at_store(&mut self, asked_to: bool) {
        let link = self.keeper.link();
        if !asked_to && link == self.link {
            return;
        }
        self.link = link;
        match self.keeper.installation.active() {
            Ok(Some(active)) if active.id != self.active.id => {
                log(&format!("release {} is active now", active.id));
                self.decision = Some(End::Replaced);
            }
            Ok(Some(_)) => {
                let changes = self.keeper.changes();
                let running = self.keeper.history.now.as_ref().map(|now| now.change);
                if let Some(change) = changes.of(&self.active.id)
                    && running != Some(change.number)
                {
                    self.keeper.history.renumber(change);
                    self.keeper.save();
                    self.keeper.status.outcome = None;
                    if self.answered.is_some() {
                        self.keeper.conclude(Outcomes::Runs);
                    }
                    self.keeper.show();
                }
            }
            Ok(None) => log("no release is active any more, and the one that runs goes on"),
            Err(e) => log(&format!("the active release cannot be read: {e}")),
        }
    }

    fn hear(&mut self, answer: i32, now: Instant) {
        // Anything else means that nobody was there.
        if answer != 0 && answer != 1 {
            return;
        }
        self.heard = now;
        if answer != 0 {
            return;
        }
        let keeper = &mut *self.keeper;
        let first = *self.answered.get_or_insert_with(|| {
            let took = now - self.started;
            log(&format!("the Agent answers after {}", duration(took)));
            keeper.history.answered(took.as_secs());
            keeper.save();
            now
        });
        keeper.status.answers = true;
        keeper.conclude(Outcomes::Runs);
        keeper.show();
        if now - first >= keeper.installation.package.timing.trial {
            if keeper.history.trial().is_some() {
                log(&format!("release {} has passed its trial", self.active.id));
            }
            keeper.history.passed();
            keeper.save();
            if keeper.delayed.take().is_some() {
                // It recovered, so nobody has to return any more.
                keeper.status.problem = None;
                keeper.show();
            }
        }
    }

    /// How long the Agent may be starting.
    fn patience(&self) -> Duration {
        let before = self.keeper.history.before.as_ref();
        let took = before.and_then(|b| b.answered).unwrap_or(0);
        let timing = self.keeper.installation.package.timing;
        timing.loading.max(Duration::from_secs(took) * SLOWER)
    }

    /// When the Agent has been silent for too long.
    fn silent_at(&self) -> Instant {
        if self.is_settled {
            return self.look_at;
        }
        let silence = self.heard + self.keeper.installation.package.timing.silence;
        match self.answered {
            None => silence.min(self.started + self.patience()),
            Some(_) => silence,
        }
    }

    fn judge(&mut self, now: Instant) {
        if self.is_settled || now < self.silent_at() {
            return;
        }
        let reason = if self.answered.is_none() && self.heard > self.started {
            format!(
                "the Agent is still starting after {}",
                duration(now - self.started)
            )
        } else {
            format!(
                "the Agent has not answered for {}",
                duration(now - self.heard)
            )
        };
        log(&reason);
        let keeper = &mut *self.keeper;
        match keeper.history.silent(reason.clone()) {
            Verdict::Return(back) => self.decision = Some(End::Silent(back, reason)),
            _ => {
                self.is_settled = true;
                keeper.history.passed();
                keeper.status.answers = false;
                keeper.conclude(Outcomes::Fails(reason));
                keeper.show();
            }
        }
        keeper.save();
    }
}

/// Collects the children that have ended: an update, and what it left behind.
fn reap_all() {
    let mut status = 0;
    // SAFETY: status is valid for writing.
    while unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) } > 0 {}
}

fn no_way_back(reason: &str, error: &str) -> String {
    format!("{reason}. There is no way back: {error}")
}

/// For people.
pub fn duration(time: Duration) -> String {
    match time.as_secs() {
        seconds @ 0..120 => format!("{seconds} s"),
        seconds @ 120..7200 => format!("{} min", seconds / 60),
        seconds @ 7200..172_800 => format!("{} h", seconds / 3600),
        seconds => format!("{} days", seconds / 86400),
    }
}
