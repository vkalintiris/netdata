// SPDX-License-Identifier: GPL-3.0-or-later
//! Netdata Cloud in a scenario: what it asks, and what becomes of the messages to it. They come from any thread.

use std::ffi::{CStr, CString};
use std::mem;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use netdata_agent::play;
use netdata_agent::sql::Statement;
use netdata_health_engine::Value;
use netdata_health_engine::definition::uuid;

use super::nodes::Nodes;
use super::spawn;
use super::step::{Step, integer_of};
use crate::entry::{Pinned, clock, lock, terminated};
use crate::{cloud, others, trace};

const CLAIM_ID: &CStr = c"00000000-0000-4000-9000-000000000000";

/// The id of the first node is another one in each run, and a scenario writes this for it.
const FIRST_NODE: &[u8] = b"ff000000-0000-4000-8000-000000000000";

/// A look at the clock moves it a little: with this pause not so often that it comes to the next second.
const PAUSE: Duration = Duration::from_micros(500);

static IS_ONLINE: AtomicBool = AtomicBool::new(false);
/// The push to Cloud and the rules of `alerts.d` run beside health, as in the Agent.
static HAS_THREADS: AtomicBool = AtomicBool::new(false);
/// What the last step wants for a message.
static AT_MESSAGE: Mutex<Option<AtMessage>> = Mutex::new(None);
/// The messages of Cloud that wait until the nodes are there again, while they are about to be removed.
static LATER: Mutex<Option<Vec<Later>>> = Mutex::new(None);
/// Where the database is kept when the Agent crashes.
static SAVES_TO: Mutex<Option<CString>> = Mutex::new(None);

/// The name of a message, and what it says.
type Later = (CString, Vec<u8>);

struct AtMessage {
    what: What,
    /// So many are taken before.
    after: i64,
}

#[derive(Clone, Copy)]
enum What {
    Refuse { times: i64, is_too_large: bool },
    Offline,
    Crash,
}

pub(crate) fn is_online() -> bool {
    IS_ONLINE.load(Ordering::Acquire)
}

pub(super) fn has_threads() -> bool {
    HAS_THREADS.load(Ordering::Acquire)
}

pub(super) fn save_at_crash(filename: &CStr) {
    *lock(&SAVES_TO) = Some(filename.into());
}

/// Gives other threads the time to do something, if there are any.
pub(crate) fn pause() {
    if has_threads() {
        thread::sleep(PAUSE);
    }
}

/// What a step wants for the next message: `None` to take it.
fn error_of_message() -> Option<i32> {
    let mut at_message = lock(&AT_MESSAGE);
    let Some(AtMessage {
        what: What::Refuse {
            times,
            is_too_large,
        },
        after: ..=0,
    }) = &mut *at_message
    else {
        return None;
    };
    let error = match is_too_large {
        true => play::TOO_LARGE,
        false => play::CANNOT_SEND,
    };
    *times -= 1;
    if *times <= 0 {
        *at_message = None;
    }
    Some(error)
}

/// A message was taken, and the Agent has not noted that yet. Returns what happens now.
fn after_message() -> Option<What> {
    let mut at_message = lock(&AT_MESSAGE);
    let next = at_message.as_mut().filter(|next| next.after > 0)?;
    next.after -= 1;
    if next.after > 0 {
        return None;
    }
    let what = next.what;
    if matches!(what, What::Offline) {
        *at_message = None;
    }
    Some(what)
}

/// Takes the place of the connection to Cloud, and returns what that would: 0 if the message was taken.
pub(crate) fn send(name: &[u8], message: &[u8]) -> i32 {
    if !is_online() {
        return play::NOT_CONNECTED;
    }

    let error = error_of_message();
    let kind = match error {
        Some(_) => "cloud_refused",
        None => "cloud",
    };
    trace::tell(kind, |record| {
        record.integer("now", clock());
        record.text("name", name);
        match error {
            Some(error) => record.integer("error", error),
            None => {
                let hex: String = message.iter().map(|byte| format!("{byte:02x}")).collect();
                record.text("hex", hex);
            }
        }
    });

    if error.is_none() {
        match after_message() {
            Some(What::Crash) => super::crash(lock(&SAVES_TO).as_deref()),
            Some(What::Offline) => IS_ONLINE.store(false, Ordering::Release),
            Some(What::Refuse { .. }) | None => {}
        }
    }
    // the other threads go on while a message is on its way
    pause();
    error.unwrap_or(0)
}

/// Keeps a message that the Agent wants to get again. Returns false if it can have it at once.
pub(crate) fn ask_later(name: &[u8], message: &[u8]) -> bool {
    let mut later = lock(&LATER);
    let Some(later) = &mut *later else {
        return false;
    };
    later.push((terminated(name), message.into()));
    trace::tell("cloud_later", |record| record.text("name", name));
    true
}

/// A message in the format of Protocol Buffers. What has its default is left out.
#[derive(Default)]
struct Message(Vec<u8>);

impl Message {
    fn varint(&mut self, mut number: u64) {
        while number > 127 {
            self.0.push(number as u8 | 128);
            number >>= 7;
        }
        self.0.push(number as u8);
    }

    fn number(mut self, field: u64, number: u64) -> Self {
        if number != 0 {
            self.varint(field << 3);
            self.varint(number);
        }
        self
    }

    fn text(mut self, field: u64, text: &[u8]) -> Self {
        self.varint(field << 3 | 2);
        self.varint(text.len() as u64);
        self.0.extend(text);
        self
    }

    fn send(&self, name: &CStr) {
        play::take_from_cloud(name, &self.0);
    }
}

/// The id that Cloud gives to a node.
fn id_of(node: Pinned<'_>) -> [u8; 16] {
    let mut id = *node.id();
    id[0] ^= 0xff;
    id
}

#[derive(Default)]
pub(super) struct Cloud {
    /// The push does not come, as when it is busy with other nodes.
    holds_push: bool,
    threads: Vec<JoinHandle<()>>,
}

impl Cloud {
    pub(super) fn push(&self) {
        if is_online() && !has_threads() && !self.holds_push {
            cloud::tell_all();
        }
    }

    /// The push to Cloud, and the rules of `alerts.d`, in threads of their own. They do not wait for the clock of the test, so no two
    /// runs are the same.
    pub(super) fn run_threads(&mut self, run: bool) {
        if HAS_THREADS.swap(run, Ordering::AcqRel) == run {
            return;
        }
        for thread in self.threads.drain(..) {
            thread.join().expect("a thread of the scenario");
        }
        if !run {
            return;
        }

        self.threads.push(spawn(|| {
            while has_threads() {
                if is_online() {
                    cloud::tell_all();
                }
                thread::sleep(PAUSE);
            }
        }));
        if let Some(others) = others::get() {
            self.threads.push(spawn(|| {
                while has_threads() {
                    others.tick();
                    thread::sleep(Duration::from_millis(1));
                }
            }));
        }
    }

    pub(super) fn play(&mut self, step: &Step, nodes: &Nodes) {
        let what = step.text_or("what", c"");
        let what = what.to_bytes();
        match what {
            b"know" => {
                if !play::claim(CLAIM_ID) {
                    step.fail("cannot claim");
                }
            }
            b"online" => IS_ONLINE.store(true, Ordering::Release),
            b"offline" if step.member("after").is_none() => {
                IS_ONLINE.store(false, Ordering::Release);
            }
            b"offline" => wait_for_message(step, What::Offline),
            b"crash" => wait_for_message(step, What::Crash),
            b"refuse" => {
                let what = What::Refuse {
                    times: step.integer("times", 1),
                    is_too_large: step.is("too_big"),
                };
                wait_for_message(step, what);
            }
            b"configs" => ask_for_definitions(),
            b"message" => send_message(step, nodes),
            b"state" => {
                let state = play::state_of_cloud();
                trace::tell("cloud_state", |record| record.text("answer", state));
            }
            b"late" => write_late(),
            b"hold" => self.holds_push = step.is_or_says_nothing("on"),
            b"busy" => set_busy(step.is_or_says_nothing("on"), nodes),
            b"threads" => self.run_threads(step.is_or_says_nothing("on")),
            _ => {}
        }

        for (number, host) in nodes.each() {
            let node = Pinned::of_host(&host);
            let id = id_of(node);
            let id_text = uuid(id);
            let own = || cloud::version(node.of);
            // the sums that Cloud has, by node: without them, those of the Agent
            let asked = || match step.member("versions") {
                Some(_) => step.list("versions").get(number).map_or(0, sum_of),
                None => own(),
            };
            let message = || Message::default().text(1, id_text.as_bytes());
            let claim = CLAIM_ID.to_bytes();
            match what {
                b"know" if step.is("only_ids") => host.give_id(&id, false),
                b"know" => {
                    host.give_id(&id, true);
                    trace::tell("cloud_node", |record| {
                        record.text("node", node.name());
                        record.text("guid", host.guid());
                        record.text("id", &id_text);
                    });
                }
                b"stream" => message().number(5, asked()).send(c"StartAlarmStreaming"),
                b"check" => {
                    let message = message().text(2, claim).number(3, asked());
                    message.send(c"SendAlarmCheckpoint");
                }
                b"snapshot" => {
                    let message = message().text(2, claim).text(5, claim);
                    message.send(c"SendAlarmSnapshot");
                }
                b"version" => trace::tell("cloud_version", |record| {
                    record.integer("now", clock());
                    record.text("id", &id_text);
                    record.integer("version", own() as i64);
                }),
                _ => {}
            }
        }
    }
}

fn sum_of(value: &Value) -> u64 {
    match value {
        Value::Large(number) => *number,
        other => integer_of(other).max(0) as u64,
    }
}

fn wait_for_message(step: &Step, what: What) {
    let after = step.integer("after", 0);
    let is_never = after == 0 && matches!(what, What::Refuse { times: ..=0, .. });
    *lock(&AT_MESSAGE) = (!is_never).then_some(AtMessage { what, after });
}

/// Cloud asks for each definition when it sees the first alert that has it: here at once for all that there are.
fn ask_for_definitions() {
    const HASHES: Statement = Statement::new("SELECT hash_id FROM alert_hash");

    let mut hashes = Vec::new();
    let is_read = HASHES.run(&[], |row| hashes.extend(row.uuid(0)));
    assert!(is_read.is_ok(), "the definitions are read");
    for hash in hashes {
        let message = Message::default().text(1, uuid(hash).as_bytes());
        message.send(c"SendAlarmConfiguration");
    }
}

/// A message of Cloud as it is, with the id of the first node put into it.
fn send_message(step: &Step, nodes: &Nodes) {
    let hex = step.text_or("hex", c"");
    let digits = hex.to_bytes().chunks(2).map(str::from_utf8);
    let byte = |digits: Result<&str, _>| u8::from_str_radix(digits.ok()?, 16).ok();
    let mut message: Vec<u8> = digits.map_while(byte).collect();

    let (_, first) = nodes.each().next().expect("the Agent itself is there");
    let id = uuid(id_of(Pinned::of_host(&first)));
    for start in 0..message.len().saturating_sub(id.len() - 1) {
        let part = &mut message[start..start + id.len()];
        if part == FIRST_NODE {
            part.copy_from_slice(id.as_bytes());
        }
    }
    play::take_from_cloud(&step.text_or("name", c""), &message);
}

/// Somebody tries to remove the nodes, until they stay after all.
fn set_busy(is_busy: bool, nodes: &Nodes) {
    let was_busy = lock(&LATER).is_some();
    if is_busy == was_busy {
        return;
    }
    for (_, host) in nodes.each() {
        host.set_busy(is_busy);
    }
    let later = mem::replace(&mut *lock(&LATER), is_busy.then(Vec::new));
    for (name, message) in later.into_iter().flatten() {
        play::take_from_cloud(&name, &message);
    }
}

/// Events that should have gone on to Cloud, or to the next queue, some seconds ago.
fn count_late() -> i64 {
    const LATE: Statement = Statement::new(
        "SELECT (SELECT COUNT(*) FROM alert_queue WHERE date_scheduled < unixepoch() - 3) + \
         (SELECT COUNT(*) FROM aclk_queue WHERE date_created < unixepoch() - 3)",
    );

    let mut count = 0;
    let is_read = LATE.run(&[], |row| count = row.number(0));
    assert!(is_read.is_ok(), "the queues are read");
    count
}

fn write_late() {
    let mut count = count_late();
    // the push does not go by the clock of the test, and is slow while the disk is busy
    for _ in 0..200 {
        if count == 0 || !has_threads() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
        count = count_late();
    }
    trace::tell("cloud_late", |record| {
        record.integer("now", clock());
        record.integer("events", count);
    });
}
