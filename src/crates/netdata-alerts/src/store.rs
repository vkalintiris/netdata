// SPDX-License-Identifier: GPL-3.0-or-later
//! The database of the alert rules, `alerts.db`: their state and the log of transitions. One commit has both, and comes before
//! anybody is told. So after a crash nobody is told twice, and nobody waits for an end that was forgotten.
use crate::{
    definition::Definition,
    files::Files,
    interface::{self as c, DbResult},
    mail::{Mail, Sent},
    transition::{Shown, Transition},
};
use netdata_alert_rules::engine::{Alert, Engine, Saved};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ffi::c_void,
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
    pub(crate) files: &'a Files,
}

/// What happened since the last commit.
#[derive(Default)]
pub(crate) struct News {
    pub(crate) transitions: Vec<Transition>,
    pub(crate) sent: Vec<Sent>,
}

#[derive(Default)]
pub(crate) struct Store {
    is_open: bool,
    /// The database could not be read at the start. What it has is older than the alerts of now, and MUST NOT mix with them.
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
}

/// After so long the state is stored even if nothing changed: it says when the rules last ran.
const LONGEST_MS: i64 = 60_000;
const CLEAN_MS: i64 = 60 * 60_000;
/// How many transitions wait for a disk that does not work.
const MOST_WAITING: usize = 100_000;

const TABLES: [&str; 6] = [
    "CREATE TABLE IF NOT EXISTS state (name TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID",
    "CREATE TABLE IF NOT EXISTS file (name TEXT PRIMARY KEY, text TEXT NOT NULL) WITHOUT ROWID",
    // `rule`: see `Engine::keyed_alerts`.
    "CREATE TABLE IF NOT EXISTS alert (id INTEGER PRIMARY KEY, rule INTEGER NOT NULL, transition_id INTEGER NOT NULL, \
     definition TEXT NOT NULL, state TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS transition (id INTEGER PRIMARY KEY, uuid TEXT NOT NULL, alert INTEGER NOT NULL, node TEXT NOT NULL, \
     definition TEXT NOT NULL, record TEXT NOT NULL, sent_ms INTEGER, exit_code INTEGER)",
    // `uuid`: see `definition.rs`. The two tables above refer to it.
    "CREATE TABLE IF NOT EXISTS definition (uuid TEXT PRIMARY KEY, record TEXT NOT NULL) WITHOUT ROWID",
    // See `mail.rs`; `alert` is not always in the table of this name, because the end of one can wait too.
    "CREATE TABLE IF NOT EXISTS mail (alert INTEGER PRIMARY KEY, state TEXT NOT NULL)",
];

#[derive(Clone, Debug)]
enum Value {
    Text(String),
    Number(i64),
}

type Rows = Vec<Vec<Value>>;

extern "C" fn no_row(_: *mut c_void, _: *const c::Cell) {}

fn run(sql: &str, rows: &[Vec<Value>]) -> Result<(), DbResult> {
    let cell = |value: &Value| match value {
        Value::Text(text) => c::Cell {
            is_text: true,
            text: c::Bytes::of(text),
            number: 0,
        },
        Value::Number(number) => c::Cell {
            is_text: false,
            text: c::Bytes::of(""),
            number: *number,
        },
    };
    let cells: Vec<_> = rows.iter().flatten().map(cell).collect();
    let columns = rows.first().map_or(0, Vec::len);
    // SAFETY: the cells and their texts are valid for the call, and `no_row` uses nothing.
    let result = unsafe {
        c::nd_alerts_db_run(
            c::Bytes::of(sql),
            cells.as_ptr(),
            columns,
            rows.len(),
            no_row,
            std::ptr::null_mut(),
        )
    };
    match result {
        DbResult::Done => Ok(()),
        result => Err(result),
    }
}

/// One statement for all rows. Without a row there is nothing to do.
fn run_each(sql: &str, rows: Rows) -> Result<(), DbResult> {
    match rows.is_empty() {
        true => Ok(()),
        false => run(sql, &rows),
    }
}

/// The rows of a query with `N` columns.
fn read<const N: usize>(sql: &str) -> Result<Vec<[Value; N]>, DbResult> {
    extern "C" fn visit<const N: usize>(context: *mut c_void, row: *const c::Cell) {
        // SAFETY: the context is the vector below, which nothing else uses during the call.
        let rows = unsafe { &mut *context.cast::<Vec<[Value; N]>>() };
        // SAFETY: a row has as many cells as the query has columns.
        let cells = unsafe { &*row.cast::<[c::Cell; N]>() };
        rows.push(cells.map(|cell| match cell.is_text {
            // SAFETY: the texts are valid for the call.
            true => Value::Text(unsafe { cell.text.text() }),
            false => Value::Number(cell.number),
        }));
    }
    let mut rows: Vec<[Value; N]> = Vec::new();
    // SAFETY: there are no cells to read, and the context is what `visit` expects.
    let result = unsafe {
        c::nd_alerts_db_run(
            c::Bytes::of(sql),
            std::ptr::null(),
            0,
            0,
            visit::<N>,
            (&raw mut rows).cast(),
        )
    };
    match result {
        DbResult::Done => Ok(rows),
        result => Err(result),
    }
}

fn json(value: &impl Serialize) -> Value {
    Value::Text(serde_json::to_string(value).expect("the state is JSON"))
}

impl Drop for Store {
    fn drop(&mut self) {
        self.close(false);
    }
}

impl Store {
    pub(crate) fn is_open(&self) -> bool {
        self.is_open
    }

    fn open(&mut self, create: bool) -> Result<(), DbResult> {
        // SAFETY: has no arguments that could be wrong.
        let result = unsafe { c::nd_alerts_db_open(create) };
        self.is_open = result == DbResult::Done;
        if !self.is_open {
            return Err(result);
        }
        TABLES.iter().try_for_each(|sql| run(sql, &[]))
    }

    fn close(&mut self, set_aside: bool) {
        if self.is_open || set_aside {
            // SAFETY: as above.
            unsafe { c::nd_alerts_db_close(set_aside) };
        }
        self.is_open = false;
    }

    /// What is in the database. A damaged one is set aside, and then the alerts start from nothing.
    pub(crate) fn load(&mut self, tell_problem: impl Fn(&str)) -> Past {
        match self.open(false).and_then(|()| self.read()) {
            Ok(past) => past,
            Err(DbResult::Missing) => Past::default(),
            Err(trouble) => {
                self.is_unread = true;
                self.alerts.clear();
                self.mails.clear();
                self.trouble(trouble, tell_problem);
                Past::default()
            }
        }
    }

    fn read(&mut self) -> Result<Past, DbResult> {
        let mut past = Past::default();
        for [name, text] in read("SELECT name, text FROM file")? {
            if let (Value::Text(name), Value::Text(text)) = (name, text) {
                past.files.push((name, text));
            }
        }
        for [last] in read("SELECT COALESCE(MAX(id), 0) FROM transition")? {
            if let Value::Number(last) = last {
                self.last_transition = last;
            }
        }
        let mut alerts = Vec::new();
        for [rule, state] in read("SELECT rule, state FROM alert ORDER BY id")? {
            let (Value::Number(rule), Value::Text(state)) = (rule, state) else {
                continue;
            };
            let StoredAlert { alert, shown } =
                serde_json::from_str(&state).map_err(|_| DbResult::Damaged)?;
            let rule = rule.cast_unsigned();
            self.alerts.insert(alert.id, changes(rule, &alert, &shown));
            past.shown.insert(alert.id, shown);
            alerts.push((rule, alert));
        }
        for [alert, state] in read("SELECT alert, state FROM mail")? {
            let (Value::Number(alert), Value::Text(state)) = (alert, state) else {
                continue;
            };
            let mail = serde_json::from_str(&state).map_err(|_| DbResult::Damaged)?;
            let alert = u32::try_from(alert).map_err(|_| DbResult::Damaged)?;
            past.mails.insert(alert, mail);
            self.mails.insert(alert);
        }
        for [value] in read("SELECT value FROM state WHERE name = 'rules'")? {
            if let Value::Text(value) = value {
                let mut saved: Saved =
                    serde_json::from_str(&value).map_err(|_| DbResult::Damaged)?;
                saved.add_alerts(std::mem::take(&mut alerts));
                past.saved = Some(saved);
            }
        }
        Ok(past)
    }

    fn trouble(&mut self, trouble: DbResult, tell_problem: impl Fn(&str)) {
        let is_damaged = trouble == DbResult::Damaged;
        self.close(is_damaged);
        if is_damaged {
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
        self.sent
            .extend(news.sent.drain(..).map(|sent| (time_ms, sent)));
        let excess = self.sent.len().saturating_sub(MOST_WAITING);
        self.sent.drain(..excess);

        let rules = state.engine.save_rules();
        let (mut now, mut changed) = (HashMap::new(), Vec::new());
        for (rule, alert) in state.engine.keyed_alerts(&rules) {
            // One that never ran has no place yet, and nothing that is worth to be stored.
            let Some(shown) = state.shown.get(&alert.id) else {
                continue;
            };
            let changes = changes(rule, alert, shown);
            now.insert(alert.id, changes);
            // At the end the values too, for the next message.
            if is_last || self.alerts.get(&alert.id) != Some(&changes) {
                changed.push(vec![
                    Value::Number(alert.id.into()),
                    Value::Number(rule.cast_signed()),
                    Value::Number(shown.transition.unwrap_or_default()),
                    Value::Text(shown.origin.definition.to_string()),
                    json(&AlertToStore { alert, shown }),
                ]);
            }
        }
        let gone = self.alerts.keys().filter(|id| !now.contains_key(id));
        let gone: Rows = gone.map(|&id| vec![Value::Number(id.into())]).collect();
        let mails: Rows = state
            .mails
            .iter()
            .filter(|(alert, mail)| !mail.is_stored || !self.mails.contains(*alert))
            .map(|(alert, mail)| vec![Value::Number((*alert).into()), json(mail)])
            .collect();
        let ended = self.mails.iter();
        let ended = ended.filter(|alert| !state.mails.contains_key(alert));
        let ended: Rows = ended
            .map(|&alert| vec![Value::Number(alert.into())])
            .collect();
        let is_due = is_last || (time_ms - self.stored_ms).abs() >= LONGEST_MS;
        let is_same = changed.is_empty() && gone.is_empty() && mails.is_empty() && ended.is_empty();
        let has_news = !is_same || !self.waiting.is_empty() || !self.sent.is_empty();
        if !is_due && !has_news && self.has_files {
            return true;
        }

        let is_cleaning = (time_ms - self.cleaned_ms).abs() >= CLEAN_MS;
        let result = (|| {
            if !self.is_open {
                self.open(true)?;
            }
            run("BEGIN IMMEDIATE", &[])?;
            if self.is_unread {
                run("DELETE FROM alert", &[])?;
                run("DELETE FROM mail", &[])?;
            }
            run_each(
                "INSERT OR REPLACE INTO alert (id, rule, transition_id, definition, state) VALUES (?, ?, ?, ?, ?)",
                changed,
            )?;
            run_each("DELETE FROM alert WHERE id = ?", gone)?;
            let definitions = self.definitions.iter();
            let new = definitions.filter(|(uuid, _)| !self.stored_definitions.contains(uuid));
            let new = new
                .map(|(uuid, text)| vec![Value::Text(uuid.to_string()), Value::Text(text.clone())]);
            run_each(
                "INSERT OR IGNORE INTO definition (uuid, record) VALUES (?, ?)",
                new.collect(),
            )?;
            let row = |transition: &Transition| {
                vec![
                    Value::Number(transition.id),
                    Value::Text(transition.uuid.to_string()),
                    Value::Number(transition.message.alert.into()),
                    Value::Text(transition.place.node.clone()),
                    Value::Text(transition.origin.definition.to_string()),
                    json(transition),
                ]
            };
            // A commit that failed can be in the file all the same, and is repeated.
            run_each(
                "INSERT OR REPLACE INTO transition (id, uuid, alert, node, definition, record) VALUES (?, ?, ?, ?, ?, ?)",
                self.waiting.iter().map(row).collect(),
            )?;
            let row = |(time_ms, sent): &(i64, Sent)| {
                [*time_ms, sent.code.into(), sent.transition]
                    .map(Value::Number)
                    .into()
            };
            run_each(
                "UPDATE transition SET sent_ms = ?, exit_code = ? WHERE id = ?",
                self.sent.iter().map(row).collect(),
            )?;
            run_each(
                "INSERT OR REPLACE INTO mail (alert, state) VALUES (?, ?)",
                mails,
            )?;
            run_each("DELETE FROM mail WHERE alert = ?", ended)?;
            if !self.has_files {
                run("DELETE FROM file", &[])?;
                let row = |(name, text): (&str, &str)| {
                    vec![Value::Text(name.into()), Value::Text(text.into())]
                };
                run_each(
                    "INSERT INTO file (name, text) VALUES (?, ?)",
                    state.files.texts().map(row).collect(),
                )?;
            }
            run(
                "INSERT OR REPLACE INTO state (name, value) VALUES ('rules', ?)",
                &[vec![json(&rules)]],
            )?;
            if is_cleaning {
                // The last one of an alert that is still there stays.
                let oldest = Value::Number((time_ms - self.retention_ms).saturating_mul(1000));
                run(
                    "DELETE FROM transition WHERE id < ? AND id NOT IN (SELECT transition_id FROM alert)",
                    &[vec![oldest]],
                )?;
                run(
                    "DELETE FROM definition WHERE uuid NOT IN (SELECT definition FROM alert UNION SELECT definition FROM transition)",
                    &[],
                )?;
            }
            run("COMMIT", &[])
        })();
        let is_stored = result.is_ok();
        match result {
            Ok(()) => {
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
                self.is_failing = false;
            }
            Err(trouble) => self.trouble(trouble, tell_problem),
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
