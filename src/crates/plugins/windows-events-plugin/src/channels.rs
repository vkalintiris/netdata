// SPDX-License-Identifier: GPL-3.0-or-later
//! The channels that have events, and the groups by which users select them.
//!
//! Windows has more than a thousand channels, and to look at each takes long. So that is done in the background: when a
//! call comes and the last look was a while ago. The call goes on with what is known. An event that comes meanwhile is
//! found all the same, as all channels are read that can have new ones; only a channel that was empty until now shows up
//! a little later.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use logs_query::{ALL_SOURCES, Direction, Source, SourceFacts};

use crate::event_log::{ChannelConfig, ChannelType, Event, EventLog, Reader, Size};

/// What is older than this is not good enough for an answer, if a scan helps.
const TOO_OLD: Duration = Duration::from_secs(300);
/// The least time between two scans, and how often one that takes long must fit into it: at most a twentieth of a
/// processor works for scans, however often users ask.
const PAUSE: Duration = Duration::from_secs(10);
const PAUSE_BY_DURATION: u32 = 20;
/// How long one channel may take to show an event.
const PATIENCE: Duration = Duration::from_secs(5);

/// How far the time of an event may be from its place in a channel.
const DISORDER_USEC: u64 = 10_000_000;
/// Events of other machines come in the order in which they arrive, by default up to 15 minutes late.
const DISORDER_OF_FORWARDED_USEC: u64 = 3_600_000_000;

const ADMIN: u64 = 1 << 1;
const OPERATIONAL: u64 = 1 << 2;
const ANALYTIC: u64 = 1 << 3;
const DEBUG: u64 = 1 << 4;
const WINDOWS: u64 = 1 << 5;
const ENABLED: u64 = 1 << 6;
const DISABLED: u64 = 1 << 7;
const FORWARDED: u64 = 1 << 8;
const CLASSIC: u64 = 1 << 9;
const BACKUP: u64 = 1 << 10;
const OVERWRITE: u64 = 1 << 11;
const STOP_WHEN_FULL: u64 = 1 << 12;
const RETAIN_AND_BACKUP: u64 = 1 << 13;

pub const GROUPS: &[(&str, u64)] = &[
    ("All", ALL_SOURCES),
    ("All-Admin", ADMIN),
    ("All-Operational", OPERATIONAL),
    ("All-Analytic", ANALYTIC),
    ("All-Debug", DEBUG),
    ("All-Windows", WINDOWS),
    ("All-Enabled", ENABLED),
    ("All-Disabled", DISABLED),
    ("All-Forwarded", FORWARDED),
    ("All-Classic", CLASSIC),
    ("All-In-Backup-Mode", BACKUP),
    ("All-In-Overwrite-Mode", OVERWRITE),
    ("All-In-StopWhenFull-Mode", STOP_WHEN_FULL),
    ("All-In-RetainAndBackup-Mode", RETAIN_AND_BACKUP),
];

/// The logs that every Windows has.
const WINDOWS_LOGS: &[&str] = &["Application", "Security", "Setup", "System"];
/// Who owns the channels for events of other machines.
const COLLECTOR: &str = "Microsoft-Windows-EventCollector";
/// They have a line for each request to the agent, so users have to ask for them.
const NOT_SELECTED: &[&str] = &["NetdataWEL", "Netdata/Access"];

/// A channel that has events.
#[derive(Clone, Debug)]
struct Channel {
    name: String,
    groups: u64,
    /// The name for all channels of its owner.
    all_of: Option<String>,
    /// The number of its newest event.
    last_record: u64,
    facts: SourceFacts,
    /// How much the newest event is before the oldest one. The clock of a new machine is often wrong until it has a
    /// network, and its first events are then from the future.
    step_back_usec: u64,
}

impl Channel {
    fn new(name: &str, config: &ChannelConfig) -> Self {
        let mut groups = ALL_SOURCES;
        groups |= match config.channel_type {
            ChannelType::Admin => ADMIN,
            ChannelType::Operational => OPERATIONAL,
            ChannelType::Analytic => ANALYTIC,
            ChannelType::Debug => DEBUG,
            ChannelType::Unknown => 0,
        };
        groups |= if config.is_enabled { ENABLED } else { DISABLED };
        groups |= match (config.keeps_old, config.is_archived) {
            (false, true) => BACKUP,
            (false, false) => OVERWRITE,
            (true, false) => STOP_WHEN_FULL,
            (true, true) => RETAIN_AND_BACKUP,
        };
        if config.is_classic {
            groups |= CLASSIC;
        }
        if config.owner.eq_ignore_ascii_case(COLLECTOR) {
            groups |= FORWARDED;
        }
        let is_log = |log: &&str| log.eq_ignore_ascii_case(name);
        if WINDOWS_LOGS.iter().any(is_log) {
            groups |= WINDOWS;
        }
        let owner = match name.starts_with("Netdata") {
            true => "Netdata",
            false => config.owner.trim(),
        };
        Self {
            name: name.to_owned(),
            groups,
            all_of: (!owner.is_empty()).then(|| format!("All-Of-{}", as_word(owner))),
            last_record: 0,
            facts: SourceFacts::default(),
            step_back_usec: 0,
        }
    }

    fn source(&self, has_siblings: bool) -> Source {
        Source {
            name: self.name.clone(),
            collections: self
                .all_of
                .iter()
                .filter(|_| has_siblings)
                .cloned()
                .collect(),
            groups: self.groups,
            facts: self.facts,
            default_selected: !NOT_SELECTED.contains(&self.name.as_str()),
            disorder_usec: self.step_back_usec
                + match self.groups & FORWARDED {
                    0 => DISORDER_USEC,
                    _ => DISORDER_OF_FORWARDED_USEC,
                },
        }
    }
}

/// True for a channel whose events may be in any order.
pub fn is_disordered(source: &Source) -> bool {
    source.disorder_usec > DISORDER_USEC
}

/// True when the channel can have got events since it was looked at.
pub fn may_grow(source: &Source) -> bool {
    source.groups & ENABLED != 0
}

/// A name that can stand in a call, whose words end at spaces.
fn as_word(name: &str) -> String {
    let forbidden = |one: char| one.is_whitespace() || "%+|:".contains(one);
    let words: Vec<&str> = name.split_whitespace().collect();
    words.join("_").replace(forbidden, "_")
}

/// The channels at one time.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub sources: Vec<Source>,
    /// Changes when a channel comes or goes.
    pub version: u64,
}

#[derive(Default)]
struct State {
    channels: Vec<Channel>,
    found: Arc<Found>,
    /// When the last scan ended, and how long it took.
    scanned: Option<(Instant, Duration)>,
    is_scanning: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    scanned: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Channels<L> {
    event_log: Arc<L>,
    shared: Arc<Shared>,
}

impl<L: EventLog> Channels<L> {
    /// Starts the first scan too.
    pub fn new(event_log: Arc<L>) -> Self {
        let channels = Self {
            event_log,
            shared: Arc::default(),
        };
        channels.scan_if_due(&mut channels.shared.lock());
        channels
    }

    /// The channels that have events. It waits only when nothing good enough is known, and `None` means that it waited
    /// for the whole time and still knows nothing.
    pub fn get(&self, patience: Duration) -> Option<Arc<Found>> {
        let mut state = self.shared.lock();
        self.scan_if_due(&mut state);
        let is_waiting = |state: &mut State| {
            let is_good = |(at, _): (Instant, _)| at.elapsed() < TOO_OLD;
            state.is_scanning && !state.scanned.is_some_and(is_good)
        };
        let scanned = &self.shared.scanned;
        let wait = scanned.wait_timeout_while(state, patience, is_waiting);
        let (state, _) = wait.unwrap_or_else(PoisonError::into_inner);
        state.scanned.map(|_| state.found.clone())
    }

    fn scan_if_due(&self, state: &mut State) {
        let is_due = state.scanned.is_none_or(|(at, took)| {
            at.elapsed() >= PAUSE.max(took.saturating_mul(PAUSE_BY_DURATION))
        });
        if state.is_scanning || !is_due {
            return;
        }
        let (event_log, shared) = (self.event_log.clone(), self.shared.clone());
        let before = state.channels.clone();
        let thread = std::thread::Builder::new().name("CHANNELS".into());
        let started = thread.spawn(move || {
            let started = Instant::now();
            let result = scan(&*event_log, &before);
            let mut state = shared.lock();
            match result {
                Ok(channels) => state.update(channels),
                Err(error) => tracing::error!("cannot list the channels of events: {error}"),
            }
            state.scanned = Some((Instant::now(), started.elapsed()));
            state.is_scanning = false;
            shared.scanned.notify_all();
        });
        match started {
            Ok(_) => state.is_scanning = true,
            Err(error) => tracing::error!("cannot start to scan the channels of events: {error}"),
        }
    }
}

impl State {
    fn update(&mut self, channels: Vec<Channel>) {
        let mut siblings: HashMap<&str, usize> = HashMap::new();
        for all_of in channels
            .iter()
            .filter_map(|channel| channel.all_of.as_deref())
        {
            *siblings.entry(all_of).or_default() += 1;
        }
        let has_siblings = |channel: &Channel| {
            let count = channel
                .all_of
                .as_deref()
                .and_then(|name| siblings.get(name));
            count.is_some_and(|count| *count > 1)
        };
        let sources = channels
            .iter()
            .map(|channel| channel.source(has_siblings(channel)))
            .collect();
        let names = |channels: &[Channel]| -> Vec<String> {
            channels.iter().map(|one| one.name.clone()).collect()
        };
        let version = match self.found.version {
            // another number than that of the program that ran before
            0 => now_usec(),
            version if names(&channels) != names(&self.channels) => version + 1,
            version => version,
        };
        self.channels = channels;
        self.found = Arc::new(Found { sources, version });
    }
}

fn now_usec() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(1, |now| now.as_micros() as u64)
}

fn scan(event_log: &impl EventLog, before: &[Channel]) -> io::Result<Vec<Channel>> {
    let mut names = event_log.channels()?;
    names.sort_unstable();
    let before: HashMap<&str, &Channel> = before.iter().map(|one| (&*one.name, one)).collect();
    let mut channels = Vec::new();
    for name in names {
        match look_at(event_log, &name, before.get(&*name).copied()) {
            Ok(channel) => channels.extend(channel),
            // some can never be read, as those for debugging while they are switched on
            Err(error) => tracing::trace!("channel '{name}' is left out: {error}"),
        }
    }
    Ok(channels)
}

/// `None` for a channel without events.
fn look_at(
    event_log: &impl EventLog,
    name: &str,
    before: Option<&Channel>,
) -> io::Result<Option<Channel>> {
    let Some(last) = first_event(event_log, name, Direction::Backward)? else {
        return Ok(None);
    };
    let mut channel = Channel::new(name, &event_log.config(name).unwrap_or_default());
    channel.last_record = last.record;
    let is_same = |before: &&Channel| {
        before.last_record == last.record && before.facts.last_usec == Some(last.time_usec)
    };
    if let Some(before) = before.filter(is_same) {
        channel.facts = before.facts;
        channel.step_back_usec = before.step_back_usec;
        return Ok(Some(channel));
    }
    let first = first_event(event_log, name, Direction::Forward)?.unwrap_or_else(|| last.clone());
    let size = event_log.size(name).unwrap_or_else(|_| Size {
        bytes: 0,
        events: last.record.saturating_sub(first.record) + 1,
    });
    channel.step_back_usec = first.time_usec.saturating_sub(last.time_usec);
    channel.facts = SourceFacts {
        size: size.bytes,
        entries: size.events,
        // they may be the wrong way round
        first_usec: Some(first.time_usec.min(last.time_usec)),
        last_usec: Some(last.time_usec.max(first.time_usec)),
    };
    Ok(Some(channel))
}

fn first_event(
    event_log: &impl EventLog,
    channel: &str,
    direction: Direction,
) -> io::Result<Option<Event>> {
    let started = Instant::now();
    let mut reader = event_log.read(channel, "*", direction)?;
    let mut event = Event::default();
    loop {
        match reader.next(&mut event) {
            Ok(found) => return Ok(found.map(|_| event)),
            Err(error)
                if error.kind() == io::ErrorKind::TimedOut && started.elapsed() < PATIENCE => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeLog, SECOND, START, event};

    fn groups(name: &str, config: &ChannelConfig) -> Vec<&'static str> {
        let channel = Channel::new(name, config);
        GROUPS
            .iter()
            .filter(|(_, bit)| channel.groups & bit != 0)
            .map(|(name, _)| *name)
            .collect()
    }

    #[test]
    fn a_channel_is_in_the_groups_of_its_configuration() {
        let classic = ChannelConfig {
            channel_type: ChannelType::Admin,
            is_classic: true,
            is_enabled: true,
            ..ChannelConfig::default()
        };
        assert_eq!(
            groups("system", &classic),
            [
                "All",
                "All-Admin",
                "All-Windows",
                "All-Enabled",
                "All-Classic",
                "All-In-Overwrite-Mode"
            ]
        );
        let forwarded = ChannelConfig {
            channel_type: ChannelType::Operational,
            owner: "Microsoft-Windows-EventCollector".into(),
            keeps_old: true,
            is_archived: true,
            ..ChannelConfig::default()
        };
        assert_eq!(
            groups("ForwardedEvents", &forwarded),
            [
                "All",
                "All-Operational",
                "All-Disabled",
                "All-Forwarded",
                "All-In-RetainAndBackup-Mode"
            ]
        );
    }

    #[test]
    fn a_channel_is_in_the_group_of_its_type() {
        for (channel_type, group) in [
            (ChannelType::Analytic, "All-Analytic"),
            (ChannelType::Debug, "All-Debug"),
        ] {
            let config = ChannelConfig {
                channel_type,
                ..ChannelConfig::default()
            };
            assert!(groups("X", &config).contains(&group));
        }
    }

    #[test]
    fn owners_become_words() {
        assert_eq!(as_word(" A  B:c|d%e+f "), "A_B_c_d_e_f");
        let owned = ChannelConfig {
            owner: "Some Program".into(),
            ..ChannelConfig::default()
        };
        let all_of = |name: &str| Channel::new(name, &owned).all_of.unwrap();
        assert_eq!(all_of("X/Admin"), "All-Of-Some_Program");
        assert_eq!(all_of("Netdata/Access"), "All-Of-Netdata");
        assert_eq!(Channel::new("X", &ChannelConfig::default()).all_of, None);
    }

    #[test]
    fn only_channels_with_events_are_sources() {
        let log = Arc::new(FakeLog::new(&[
            ("System", vec![event(0), event(60)]),
            ("Netdata/Access", vec![event(5)]),
            ("Netdata/Daemon", vec![event(5)]),
            ("Empty/Operational", vec![]),
        ]));
        log.fail_channel("Denied/Debug");
        let channels = Channels::new(log.clone());
        let found = channels.get(Duration::from_secs(60)).unwrap();
        let shown: Vec<_> = found
            .sources
            .iter()
            .map(|one| (&*one.name, one.default_selected, one.collections.len()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Netdata/Access", false, 1),
                ("Netdata/Daemon", true, 1),
                ("System", true, 0)
            ]
        );
        let facts = found.sources[2].facts;
        assert_eq!(facts.entries, 2);
        assert_eq!(facts.first_usec, Some(START));
        assert_eq!(facts.last_usec, Some(START + 60 * SECOND));

        // another call so soon does not look again
        let reads = log.reads();
        let again = channels.get(Duration::from_secs(60)).unwrap();
        assert_eq!((again.version, log.reads()), (found.version, reads));
    }

    #[test]
    fn a_second_scan_only_asks_what_changed() {
        let log = FakeLog::new(&[("A", vec![event(0)]), ("B", vec![event(0), event(1)])]);
        let mut state = State::default();
        state.update(scan(&log, &[]).unwrap());
        let version = state.found.version;
        assert_eq!(log.reads(), 4);
        log.add("B", event(2));
        state.update(scan(&log, &state.channels).unwrap());
        assert_eq!(log.reads(), 4 + 3);
        assert_eq!(state.channels[1].facts.entries, 3);
        assert_eq!(state.found.version, version);
        log.add("C", event(2));
        state.update(scan(&log, &state.channels).unwrap());
        assert_eq!(state.found.version, version + 1);
    }
}
