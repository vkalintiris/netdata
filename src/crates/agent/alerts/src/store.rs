// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/store.rs at 5e09cda807. Changed: the database is given, no static value.
//! The database of the alert rules, `alerts.db`: their state and the log of transitions. One commit has both, and comes before
//! anybody is told. So after a crash no end is forgotten, and only a message that was on its way is sent again. While the disk does
//! not work, messages go out all the same: a crash then can repeat one, or lose the end of an alert that was raised meanwhile.
//!
//! A database that cannot be written is still read. One that cannot be read either is waited for a while (see `entry.rs`), and
//! what it has is then kept apart: nothing that was not read is ever deleted.
use crate::{
    database::{self, Failure, Mode, Source},
    definition::Definition,
    files::Files,
    mail::{Mail, Sent},
    transition::{Shown, Transition},
};
use netdata_alert_rules::{
    engine::{Alert, Engine, Saved},
    settings::Level,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Deserialize)]
struct StoredAlert {
    alert: Alert,
    shown: Shown,
}

#[derive(Serialize)]
struct AlertToStore<'a> {
    alert: &'a Alert,
    shown: &'a Shown,
}

/// What an earlier Agent left.
#[derive(Default)]
pub(crate) struct Past {
    /// None when there is nothing.
    pub(crate) saved: Option<Saved>,
    pub(crate) shown: HashMap<u32, Shown>,
    pub(crate) mails: BTreeMap<u32, Mail>,
    /// Names and texts of the rule files.
    pub(crate) files: Vec<(String, String)>,
}

/// What a commit stores, besides the news.
pub(crate) struct State<'a> {
    pub(crate) engine: &'a Engine,
    pub(crate) shown: &'a HashMap<u32, Shown>,
    pub(crate) mails: &'a BTreeMap<u32, Mail>,
    /// The alerts whose mail changed since it was stored.
    pub(crate) changed: &'a BTreeSet<u32>,
    pub(crate) files: &'a Files,
}

/// What happened since the last commit.
#[derive(Default)]
pub(crate) struct News {
    pub(crate) transitions: Vec<Transition>,
    pub(crate) sent: Vec<Sent>,
}

pub(crate) struct Store {
    file: Arc<database::Alerts>,
    /// Without it the database is opened again, or made, at the next commit.
    db: Option<database::Store>,
    /// The database was given up on. What it has is older than the alerts of now, and MUST NOT mix with them.
    is_unread: bool,
    /// A number for each alert in the database, that tells whether it changed.
    alerts: HashMap<u32, u64>,
    /// The alerts with a mail in the database.
    mails: HashSet<u32>,
    /// What the rules say about the alerts of now, and perhaps earlier.
    definitions: BTreeMap<Uuid, String>,
    /// Those in the database.
    stored_definitions: HashSet<Uuid>,
    /// The rule files in the database are those in use.
    pub(crate) has_files: bool,
    /// Transitions that are not in the database yet.
    waiting: VecDeque<Transition>,
    /// The same for messages, with the time.
    sent: VecDeque<(i64, Sent)>,
    last_transition: i64,
    stored_ms: i64,
    cleaned_ms: i64,
    pub(crate) retention_ms: i64,
    /// The last commit failed, and that was told.
    is_failing: bool,
    /// How many transitions were dropped meanwhile.
    lost: usize,
}

/// After so long the state is stored even if nothing changed: it says when the rules last ran.
const LONGEST_MS: i64 = 60_000;
const CLEAN_MS: i64 = 60 * 60_000;
/// How many transitions wait for a disk that does not work.
const MOST_WAITING: usize = 100_000;

fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("the state is JSON")
}

impl Store {
    pub(crate) fn new(file: Arc<database::Alerts>) -> Self {
        Self {
            file,
            db: None,
            is_unread: false,
            alerts: HashMap::new(),
            mails: HashSet::new(),
            definitions: BTreeMap::new(),
            stored_definitions: HashSet::new(),
            has_files: false,
            waiting: VecDeque::new(),
            sent: VecDeque::new(),
            last_transition: 0,
            stored_ms: 0,
            cleaned_ms: 0,
            retention_ms: 0,
            is_failing: false,
            lost: 0,
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.db.is_some()
    }

    /// The database has other rule files than those in use, or could have: after a crash they would come back.
    pub(crate) fn has_old_files(&self) -> bool {
        !self.has_files && (self.is_open() || self.is_failing)
    }

    /// What is in the database. A damaged one is set aside, and then the alerts start from nothing. None while it cannot
    /// be read, which is worth another try.
    pub(crate) fn load(&mut self, tell_problem: impl Fn(&str)) -> Option<Past> {
        match self.read() {
            Ok(past) => Some(past),
            Err(Failure::Missing) => Some(Past::default()),
            Err(Failure::Damaged) => {
                self.trouble(Failure::Damaged, tell_problem);
                Some(Past::default())
            }
            // it cannot be written, and perhaps it can be read all the same
            Err(Failure::Failed) => {
                match self.file.read_only().and_then(|db| self.read_from(&db)) {
                    Ok(past) => {
                        self.trouble(Failure::Failed, tell_problem);
                        Some(past)
                    }
                    Err(Failure::Missing) => Some(Past::default()),
                    Err(Failure::Damaged) => {
                        self.trouble(Failure::Damaged, tell_problem);
                        Some(Past::default())
                    }
                    Err(Failure::Failed) => None,
                }
            }
        }
    }

    /// No more tries to read it. Its alerts stay in it, out of use.
    pub(crate) fn give_up(&mut self) {
        self.db = None;
        self.is_unread = true;
        self.is_failing = true;
        self.forget_read();
    }

    fn forget_read(&mut self) {
        self.alerts.clear();
        self.mails.clear();
        self.last_transition = 0;
    }

    fn read(&mut self) -> Result<Past, Failure> {
        let db = self.file.open(Mode::Existing)?;
        let past = self.read_from(&db)?;
        self.db = Some(db);
        Ok(past)
    }

    fn read_from(&mut self, db: &impl Source) -> Result<Past, Failure> {
        self.forget_read();
        let mut past = Past {
            files: db.files()?,
            ..Past::default()
        };
        self.last_transition = db.last_transition()?;
        let mut alerts = Vec::new();
        for (rule, state) in db.alerts()? {
            let StoredAlert { alert, shown } =
                serde_json::from_str(&state).map_err(|_| Failure::Damaged)?;
            self.alerts.insert(alert.id, changes(rule, &alert, &shown));
            past.shown.insert(alert.id, shown);
            alerts.push((rule, alert));
        }
        for (alert, state) in db.mails()? {
            let mail = serde_json::from_str(&state).map_err(|_| Failure::Damaged)?;
            let alert = u32::try_from(alert).map_err(|_| Failure::Damaged)?;
            past.mails.insert(alert, mail);
            self.mails.insert(alert);
        }
        if let Some(rules) = db.rules()? {
            let mut saved: Saved = serde_json::from_str(&rules).map_err(|_| Failure::Damaged)?;
            saved.add_alerts(alerts);
            past.saved = Some(saved);
        }
        Ok(past)
    }

    /// Stores how scripts ended and what people know, without the state of the rules: between two runs, and at the end of
    /// a daemon that stopped one halfway. False when that did not work; the next [`save`](Self::save) then has it too.
    pub(crate) fn save_sent(
        &mut self,
        time_ms: i64,
        mails: &BTreeMap<u32, Mail>,
        changed: &BTreeSet<u32>,
        sent: Vec<Sent>,
        tell_problem: impl Fn(&str),
    ) -> bool {
        self.note(time_ms, sent);
        // Without the state that they belong to they would only confuse.
        if self.is_failing || self.is_unread {
            return false;
        }
        let Some(mut db) = self.db.take() else {
            return false;
        };
        // Only those that changed: this is called whenever a script ends.
        let new_mails: Vec<_> = changed
            .iter()
            .filter_map(|alert| mails.get_key_value(alert))
            .collect();
        let ended: Vec<u32> = changed
            .iter()
            .filter(|alert| self.mails.contains(*alert) && !mails.contains_key(alert))
            .copied()
            .collect();
        let result = db.write(|new| {
            for (time_ms, sent) in &self.sent {
                new.note_sent(sent.transition, *time_ms, sent.code)?;
            }
            for (alert, mail) in &new_mails {
                new.put_mail(**alert, &json(mail))?;
            }
            ended.iter().try_for_each(|alert| new.delete_mail(*alert))
        });
        match result {
            Ok(()) => {
                self.db = Some(db);
                self.sent.clear();
                self.mails
                    .extend(new_mails.iter().map(|(alert, _)| **alert));
                for alert in &ended {
                    self.mails.remove(alert);
                }
                true
            }
            Err(failure) => {
                self.trouble(failure, tell_problem);
                false
            }
        }
    }

    fn note(&mut self, time_ms: i64, sent: impl IntoIterator<Item = Sent>) {
        self.sent
            .extend(sent.into_iter().map(|sent| (time_ms, sent)));
        let excess = self.sent.len().saturating_sub(MOST_WAITING);
        self.sent.drain(..excess);
    }

    fn trouble(&mut self, failure: Failure, tell_problem: impl Fn(&str)) {
        let is_damaged = failure == Failure::Damaged;
        self.db = None;
        if is_damaged {
            self.file.end_readers();
            self.file
                .set_aside(|problem| tracing::error!("ALERT RULES: {problem}"));
            self.alerts.clear();
            self.mails.clear();
            self.stored_definitions.clear();
            self.has_files = false;
            self.is_unread = false;
            tell_problem(
                "alerts.db is damaged. It is now alerts.db.bad, and a new one begins without its history",
            );
        } else if !self.is_failing {
            tell_problem(
                "alerts.db cannot be used. Alerts go on, but after a restart they begin from the last state that was stored",
            );
        }
        self.is_failing = !is_damaged;
    }

    pub(crate) fn define(&mut self, definition: &Definition) -> Uuid {
        let (uuid, text) = definition.text();
        self.definitions.insert(uuid, text);
        uuid
    }

    pub(crate) fn definition(&self, uuid: Uuid) -> Option<Definition> {
        let text = self.definitions.get(&uuid)?;
        serde_json::from_str(text).ok()
    }

    pub(crate) fn next_transition(&mut self, time_ms: i64) -> i64 {
        self.last_transition = (self.last_transition + 1).max(time_ms.saturating_mul(1000));
        self.last_transition
    }

    /// Stores what changed since the last time. When that fails, it says false, and the next call tries again.
    pub(crate) fn save(
        &mut self,
        time_ms: i64,
        state: &State<'_>,
        news: &mut News,
        is_last: bool,
        tell_problem: impl Fn(&str),
    ) -> bool {
        self.waiting.extend(news.transitions.iter().cloned());
        let excess = self.waiting.len().saturating_sub(MOST_WAITING);
        self.waiting.drain(..excess);
        self.lost += excess;
        self.note(time_ms, news.sent.drain(..));

        let is_due = is_last || (time_ms - self.stored_ms).abs() >= LONGEST_MS;
        let rules = state.engine.save_rules();
        let (mut now, mut changed) = (HashMap::new(), Vec::new());
        for (rule, alert) in state.engine.keyed_alerts(&rules) {
            // One that never ran has no place yet, and nothing that is worth to be stored.
            let Some(shown) = state.shown.get(&alert.id) else {
                continue;
            };
            let changes = changes(rule, alert, shown);
            now.insert(alert.id, changes);
            // The values too at the end, and of raised alerts each minute: the next message and the dashboard have them.
            let has_value = is_last || is_due && alert.shown() > Level::Clear;
            if has_value || self.alerts.get(&alert.id) != Some(&changes) {
                changed.push((rule, alert, shown));
            }
        }
        let gone = self.alerts.keys().filter(|id| !now.contains_key(id));
        let gone: Vec<u32> = gone.copied().collect();
        let mails = state.mails.iter();
        let mails: Vec<_> = mails
            .filter(|(alert, _)| state.changed.contains(*alert) || !self.mails.contains(*alert))
            .collect();
        let ended = self.mails.iter();
        let ended = ended.filter(|alert| !state.mails.contains_key(alert));
        let ended: Vec<u32> = ended.copied().collect();
        let is_same = changed.is_empty() && gone.is_empty() && mails.is_empty() && ended.is_empty();
        let has_news = !is_same || !self.waiting.is_empty() || !self.sent.is_empty();
        if !is_due && !has_news && self.has_files {
            return true;
        }

        let is_cleaning = (time_ms - self.cleaned_ms).abs() >= CLEAN_MS;
        let write = |new: &database::Change<'_>| {
            if self.is_unread {
                new.keep_unread()?;
            }
            for (rule, alert, shown) in changed {
                let transition = shown.transition.unwrap_or_default();
                let state = json(&AlertToStore { alert, shown });
                new.put_alert(alert.id, rule, transition, shown.origin.definition, &state)?;
            }
            gone.iter().try_for_each(|id| new.delete_alert(*id))?;
            for (uuid, record) in &self.definitions {
                if !self.stored_definitions.contains(uuid) {
                    new.put_definition(*uuid, record)?;
                }
            }
            for transition in &self.waiting {
                new.put_transition(&database::Transition {
                    id: transition.id,
                    uuid: transition.uuid,
                    alert: transition.message.alert,
                    node: &transition.place.node,
                    definition: transition.origin.definition,
                    record: &json(transition),
                })?;
            }
            for (time_ms, sent) in &self.sent {
                new.note_sent(sent.transition, *time_ms, sent.code)?;
            }
            for (alert, mail) in mails {
                new.put_mail(*alert, &json(mail))?;
            }
            ended.iter().try_for_each(|alert| new.delete_mail(*alert))?;
            if !self.has_files {
                new.put_files(state.files.texts())?;
            }
            new.put_rules(&json(&rules))?;
            if is_cleaning {
                new.delete_before((time_ms - self.retention_ms).saturating_mul(1000))?;
            }
            Ok(())
        };
        let db = self
            .db
            .take()
            .map_or_else(|| self.file.open(Mode::Create), Ok);
        let result = db.and_then(|mut db| {
            db.write(write)?;
            Ok(db)
        });
        let is_stored = result.is_ok();
        match result {
            Ok(db) => {
                self.db = Some(db);
                self.alerts = now;
                self.waiting.clear();
                self.sent.clear();
                self.mails = state.mails.keys().copied().collect();
                self.has_files = true;
                self.is_unread = false;
                self.stored_ms = time_ms;
                if is_cleaning {
                    self.cleaned_ms = time_ms;
                    let used = state.shown.values().map(|shown| shown.origin.definition);
                    let used: HashSet<_> = used.collect();
                    self.definitions.retain(|uuid, _| used.contains(uuid));
                }
                self.stored_definitions = self.definitions.keys().copied().collect();
                if std::mem::take(&mut self.is_failing) {
                    tell_problem(&match std::mem::take(&mut self.lost) {
                        0 => "alerts.db works again, and has all changes".into(),
                        lost => format!("alerts.db works again, without {lost} older changes"),
                    });
                }
            }
            Err(failure) => self.trouble(failure, tell_problem),
        }
        is_stored
    }
}

/// Another number when the alert has to be stored again.
fn changes(rule: u64, alert: &Alert, shown: &Shown) -> u64 {
    use twox_hash::XxHash64;
    let (high, low) = shown.origin.definition.as_u64_pair();
    let numbers = [
        rule,
        high,
        low,
        alert.fingerprint(),
        shown.transition.unwrap_or_default().cast_unsigned(),
    ];
    XxHash64::oneshot(0, &numbers.map(u64::to_le_bytes).concat())
}
