// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/mail.rs at 5e09cda807. Changed: who sends can borrow from the run, see `Mails::send`.
//! What people were told, and what they still have to be told. A message goes out when the level of an alert is another one than in
//! the last message, and nobody silenced it. So a silence that ends while the alert is raised sends it then, and an alert that
//! went up and down meanwhile sends nothing. Waiting messages go by urgency: critical, warning, clear; then in the order in
//! which their alerts began to wait.
use crate::transition::Transition;
use netdata_alert_rules::{engine::value_as_text, settings::Level};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
    panic::{AssertUnwindSafe, catch_unwind},
};

/// The script can take long, and starts programs of its own.
const MOST_AT_ONCE: usize = 8;
/// While more than [`MANY`] messages wait: more of them then end between two looks, and share one commit.
const MOST_WHILE_MANY: usize = 32;
const MANY: usize = 64;
/// After a script that could not be started: the first pause, and the longest.
const PAUSE_MS: i64 = 1000;
const LONGEST_PAUSE_MS: i64 = 64_000;

/// The last message about an alert.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(crate) struct Told {
    pub(crate) level: Level,
    /// All who were told that the alert is raised. None is the default.
    pub(crate) to: Vec<Option<String>>,
    #[serde(with = "value_as_text")]
    pub(crate) value: Option<f64>,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Mail {
    pub(crate) told: Told,
    /// The last change of level, until people know it. Those before it do not matter any more.
    pub(crate) waiting: Option<Transition>,
    /// The number of the change since which the alert waits: its place in the line.
    #[serde(default)]
    place: i64,
}

/// Where a waiting message is in the line.
type Place = (Reverse<Level>, i64, u32);

/// How a script ended, for the log.
#[derive(Debug, PartialEq)]
pub(crate) struct Sent {
    pub(crate) transition: i64,
    pub(crate) code: i32,
}

/// Who brings the messages.
pub(crate) trait Post {
    /// A message on its way. When it is dropped, it does not arrive.
    type Letter;

    fn is_silenced(&self, transition: &Transition) -> bool;

    /// `before` is what people know. None when no script started, so nobody can have the message.
    fn send(
        &self,
        transition: &Transition,
        before: &Told,
        to: &[Option<String>],
    ) -> Option<Self::Letter>;

    /// The exit code of the script, once it ended.
    fn result(letter: &mut Self::Letter) -> Option<i32>;

    /// Drops letters that have a result, or that nobody waits for any more.
    fn end(letters: Vec<Self::Letter>);
}

pub(crate) struct Mails<P: Post> {
    /// By the number of the alert.
    all: BTreeMap<u32, Mail>,
    /// The alerts that wait for a script.
    line: BTreeSet<Place>,
    /// The places of alerts that had nothing to say for a while, until the line is empty.
    left: HashMap<u32, i64>,
    /// The alerts whose mail the database does not have as it is.
    changed: BTreeSet<u32>,
    /// What people know when the message arrived, and of which transition it is.
    on_way: BTreeMap<u32, (Told, i64, P::Letter)>,
    /// No script starts before this time, because the last one could not be started.
    paused_until_ms: i64,
    pause_ms: i64,
}

impl<P: Post> Mails<P> {
    pub(crate) fn new(all: BTreeMap<u32, Mail>) -> Self {
        let alerts: Vec<u32> = all.keys().copied().collect();
        let mut mails = Self {
            all,
            line: BTreeSet::new(),
            left: HashMap::new(),
            changed: BTreeSet::new(),
            on_way: BTreeMap::new(),
            paused_until_ms: 0,
            pause_ms: 0,
        };
        for alert in alerts {
            mails.settle(alert);
        }
        mails
    }

    pub(crate) fn all(&self) -> &BTreeMap<u32, Mail> {
        &self.all
    }

    pub(crate) fn changed(&self) -> &BTreeSet<u32> {
        &self.changed
    }

    /// The database has all of them as they are.
    pub(crate) fn set_stored(&mut self) {
        self.changed.clear();
    }

    pub(crate) fn is_busy(&self) -> bool {
        !self.on_way.is_empty() || !self.line.is_empty()
    }

    pub(crate) fn is_any_on_way(&self) -> bool {
        !self.on_way.is_empty()
    }

    pub(crate) fn add(&mut self, transition: &Transition) {
        let alert = transition.message.alert;
        let sent = self.on_way.get(&alert).map(|(_, id, _)| *id);
        let mail = self.all.entry(alert).or_default();
        match &mail.waiting {
            // It keeps its place, also when it changes all the time.
            Some(old) if Some(old.id) != sent => {
                self.line
                    .remove(&(Reverse(old.message.to), mail.place, alert));
            }
            _ => mail.place = self.left.remove(&alert).unwrap_or(transition.id),
        }
        mail.waiting = Some(transition.clone());
        self.changed.insert(alert);
        self.settle(alert);
    }

    /// Puts an alert that has no script into the line, or drops what is no news.
    fn settle(&mut self, alert: u32) {
        if self.on_way.contains_key(&alert) {
            return;
        }
        let Some(mail) = self.all.get_mut(&alert) else {
            return;
        };
        if let Some(transition) = &mail.waiting {
            let message = &transition.message;
            if message.to != mail.told.level && message.is_sent {
                self.line.insert((Reverse(message.to), mail.place, alert));
                return;
            }
            mail.told.level = message.to;
            mail.waiting = None;
            self.left.insert(alert, mail.place);
            self.changed.insert(alert);
        }
        if mail.told.level == Level::Clear {
            self.all.remove(&alert);
            self.changed.insert(alert);
        }
    }

    /// Takes note of the messages that arrived. One that failed is not sent again: some of the recipients may have it.
    pub(crate) fn collect(&mut self) -> Vec<Sent> {
        let (mut sent, mut ended, mut alerts) = (Vec::new(), Vec::new(), Vec::new());
        for (alert, (told, transition, mut letter)) in std::mem::take(&mut self.on_way) {
            let Some(code) = P::result(&mut letter) else {
                self.on_way.insert(alert, (told, transition, letter));
                continue;
            };
            ended.push(letter);
            let mail = self.all.entry(alert).or_default();
            mail.told = told;
            mail.waiting = mail.waiting.take().filter(|new| new.id != transition);
            self.changed.insert(alert);
            alerts.push(alert);
            sent.push(Sent { transition, code });
        }
        P::end(ended);
        for alert in alerts {
            self.settle(alert);
        }
        sent
    }

    /// Sends what can go now. The state is stored before, unless the disk does not work.
    pub(crate) fn send<Q: Post<Letter = P::Letter>>(&mut self, time_ms: i64, post: &Q) {
        // The clock can go back.
        if (0..=LONGEST_PAUSE_MS).contains(&(self.paused_until_ms - time_ms - 1)) {
            return;
        }
        let at_once = if self.line.len() > MANY {
            MOST_WHILE_MANY
        } else {
            MOST_AT_ONCE
        };
        let mut kept = Vec::new();
        while self.on_way.len() < at_once {
            let Some(place) = self.line.pop_first() else {
                break;
            };
            let alert = place.2;
            let Some(mail) = self.all.get(&alert) else {
                continue;
            };
            let Some(transition) = &mail.waiting else {
                continue;
            };
            let message = &transition.message;
            let id = transition.id;
            // An end is for all who know of the alert, also when somebody else was told last.
            let before = match mail.told.level {
                Level::Clear => &[][..],
                _ => &mail.told.to,
            };
            let mut told = Told {
                level: message.to,
                to: before.to_vec(),
                value: message.value,
            };
            // A panic costs this message only.
            let posted = catch_unwind(AssertUnwindSafe(|| {
                if post.is_silenced(transition) {
                    return None;
                }
                Some(if message.to == Level::Clear {
                    post.send(transition, &mail.told, &told.to)
                } else {
                    if !told.to.contains(&message.notify) {
                        told.to.push(message.notify.clone());
                    }
                    let to = std::slice::from_ref(&message.notify);
                    post.send(transition, &mail.told, to)
                })
            }));
            let letter = match posted {
                Ok(Some(letter)) => letter,
                Ok(None) => {
                    kept.push(place);
                    continue;
                }
                Err(_) => {
                    let alert_number = message.alert;
                    tracing::error!(
                        source = "health",
                        "ALERT RULES: a defect stopped a message of the alert {alert_number}"
                    );
                    if let Some(mail) = self.all.get_mut(&alert) {
                        mail.waiting = None;
                        self.changed.insert(alert);
                    }
                    self.settle(alert);
                    continue;
                }
            };
            // What keeps one script from starting keeps the others too.
            let Some(letter) = letter else {
                self.pause_ms = (self.pause_ms * 2).clamp(PAUSE_MS, LONGEST_PAUSE_MS);
                self.paused_until_ms = time_ms + self.pause_ms;
                kept.push(place);
                break;
            };
            self.pause_ms = 0;
            self.on_way.insert(alert, (told, id, letter));
        }
        self.line.extend(kept);
        if !self.is_busy() {
            self.left.clear();
        }
    }

    /// Gives up what is on its way.
    pub(crate) fn stop(&mut self) {
        let on_way = std::mem::take(&mut self.on_way);
        P::end(on_way.into_values().map(|(_, _, letter)| letter).collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// The alert, the level that people knew, the new one, and who gets it.
    type Note = (u32, Level, Level, Vec<Option<String>>);

    /// Notes each message; a letter arrives when it is asked for the second time.
    #[derive(Default)]
    struct Notes {
        sent: RefCell<Vec<Note>>,
        silenced: RefCell<Vec<u32>>,
        /// Scripts cannot be started.
        is_broken: Cell<bool>,
        /// A message about this alert panics.
        panics: Cell<Option<u32>>,
    }

    impl Post for Notes {
        type Letter = u32;

        fn is_silenced(&self, transition: &Transition) -> bool {
            self.silenced.borrow().contains(&transition.message.alert)
        }

        fn send(
            &self,
            transition: &Transition,
            before: &Told,
            to: &[Option<String>],
        ) -> Option<u32> {
            let message = &transition.message;
            assert_ne!(Some(message.alert), self.panics.get(), "asked for");
            let note = (message.alert, before.level, message.to, to.to_vec());
            self.sent.borrow_mut().push(note);
            (!self.is_broken.get()).then_some(0)
        }

        fn result(letter: &mut u32) -> Option<i32> {
            *letter += 1;
            (*letter > 1).then_some(0)
        }

        fn end(_letters: Vec<u32>) {}
    }

    fn change(id: i64, alert: u32, to: Level) -> Transition {
        let mut transition = Transition::example();
        transition.id = id;
        transition.message.alert = alert;
        transition.message.to = to;
        transition.message.notify = Some("me".into());
        transition
    }

    /// Lets everything arrive that can.
    fn settle(mails: &mut Mails<Notes>, post: &Notes) -> Vec<(u32, Level, Level)> {
        for _ in 0..20 {
            mails.send(0, post);
            mails.collect();
        }
        let sent = post.sent.take().into_iter();
        sent.map(|(alert, from, to, _)| (alert, from, to)).collect()
    }

    use Level::{Clear, Critical, Warning};

    #[test]
    fn only_news_are_sent() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        mails.add(&change(1, 7, Warning));
        assert_eq!(settle(&mut mails, &post), [(7, Clear, Warning)]);
        // Up and down before anybody could be told.
        mails.add(&change(2, 7, Critical));
        mails.add(&change(3, 7, Warning));
        mails.add(&change(4, 8, Warning));
        mails.add(&change(5, 8, Clear));
        assert_eq!(settle(&mut mails, &post), []);
        mails.add(&change(6, 7, Clear));
        assert_eq!(settle(&mut mails, &post), [(7, Warning, Clear)]);
        assert!(mails.all().is_empty() && !mails.is_busy());
    }

    #[test]
    fn a_change_waits_for_the_message_before_it() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        mails.add(&change(1, 7, Warning));
        mails.send(0, &post);
        mails.add(&change(2, 7, Clear));
        mails.send(0, &post);
        assert_eq!(post.sent.borrow().len(), 1);
        assert_eq!(
            settle(&mut mails, &post),
            [(7, Clear, Warning), (7, Warning, Clear)]
        );
        assert!(mails.all().is_empty());
    }

    #[test]
    fn a_silence_that_ends_sends_what_is_still_so() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        post.silenced.borrow_mut().extend([7, 8]);
        mails.add(&change(1, 7, Warning));
        mails.add(&change(2, 8, Warning));
        assert_eq!(settle(&mut mails, &post), []);
        mails.add(&change(3, 8, Clear));
        post.silenced.borrow_mut().clear();
        assert_eq!(settle(&mut mails, &post), [(7, Clear, Warning)]);
    }

    #[test]
    fn an_end_that_nobody_wants() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        mails.add(&change(1, 7, Warning));
        settle(&mut mails, &post);
        let mut end = change(2, 7, Clear);
        end.message.is_sent = false;
        mails.add(&end);
        assert_eq!(settle(&mut mails, &post), []);
        // The next one is news again.
        mails.add(&change(3, 7, Warning));
        assert_eq!(settle(&mut mails, &post), [(7, Clear, Warning)]);
    }

    #[test]
    fn all_who_were_told_hear_of_the_end() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        let (me, you) = (Some("me".to_owned()), None);
        let steps = [
            (Warning, &me, vec![me.clone()]),
            (Critical, &you, vec![you.clone()]),
            (Clear, &you, vec![me.clone(), you.clone()]),
            // Those of an earlier time do not count.
            (Warning, &you, vec![you.clone()]),
            (Clear, &you, vec![you.clone()]),
        ];
        for (id, (level, notify, told)) in (1..).zip(steps) {
            let mut transition = change(id, 7, level);
            transition.message.notify.clone_from(notify);
            mails.add(&transition);
            mails.send(0, &post);
            assert_eq!(post.sent.take()[0].3, told, "step {id}");
            settle(&mut mails, &post);
        }
    }

    #[test]
    fn a_few_at_once_and_the_oldest_first() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        for number in 0..20 {
            mails.add(&change(100 - i64::from(number), number, Warning));
        }
        mails.send(0, &post);
        let first: Vec<_> = post.sent.borrow().iter().map(|note| note.0).collect();
        assert_eq!(first, (12..20).rev().collect::<Vec<_>>());
        assert_eq!(settle(&mut mails, &post).len(), 20);
    }

    #[test]
    fn a_message_that_panics_costs_only_itself() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        post.panics.set(Some(7));
        mails.add(&change(1, 7, Warning));
        mails.add(&change(2, 8, Warning));
        assert_eq!(settle(&mut mails, &post), [(8, Clear, Warning)]);
        assert!(!mails.is_busy());
    }

    #[test]
    fn a_script_that_cannot_start_told_nobody() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        post.is_broken.set(true);
        mails.add(&change(1, 7, Warning));
        mails.add(&change(2, 8, Warning));
        let tried: Vec<_> = (0..200)
            .filter(|second| {
                mails.send(second * 1000, &post);
                mails.collect();
                !post.sent.take().is_empty()
            })
            .collect();
        assert_eq!(tried, [0, 1, 3, 7, 15, 31, 63, 127, 191]);
        assert_eq!(mails.all()[&7].told.level, Clear);
        // The database has them for after a restart.
        assert!(mails.all().values().all(|mail| mail.waiting.is_some()));
        // Nobody knows of this one, so nobody has to hear of its end.
        mails.add(&change(3, 8, Clear));
        post.is_broken.set(false);
        mails.send(200_000, &post);
        assert_eq!(post.sent.take(), []);
        mails.send(255_000, &post);
        assert_eq!(settle(&mut mails, &post), [(7, Clear, Warning)]);
        // Neither the pause nor a clock that goes back holds up the next one.
        mails.add(&change(4, 7, Clear));
        assert_eq!(settle(&mut mails, &post), [(7, Warning, Clear)]);
    }

    #[test]
    fn a_restart_sends_again_what_did_not_arrive() {
        let (post, mut mails) = (Notes::default(), Mails::<Notes>::new(BTreeMap::new()));
        mails.add(&change(1, 7, Warning));
        mails.send(0, &post);
        let text = serde_json::to_string(mails.all()).expect("JSON");
        let mut mails: Mails<Notes> = Mails::new(serde_json::from_str(&text).expect("the same"));
        assert_eq!(
            settle(&mut mails, &post),
            [(7, Clear, Warning), (7, Clear, Warning)]
        );
    }

    fn alerts_sent(post: &Notes) -> Vec<u32> {
        post.sent.take().into_iter().map(|note| note.0).collect()
    }

    #[test]
    fn an_alert_that_changes_keeps_its_place() {
        let post = Notes::default();
        let mut mails: Mails<Notes> = Mails::new(BTreeMap::new());
        for number in 0..11 {
            mails.add(&change(1 + i64::from(number), number, Warning));
        }
        mails.send(0, &post);
        assert_eq!(alerts_sent(&post), (0..8).collect::<Vec<_>>());
        // Both change while they wait, the second one also to where there is nothing to say.
        mails.add(&change(100, 8, Clear));
        mails.add(&change(101, 9, Critical));
        mails.add(&change(102, 9, Warning));
        mails.add(&change(103, 11, Warning));
        mails.add(&change(104, 8, Warning));
        for _ in 0..3 {
            mails.send(0, &post);
            mails.collect();
        }
        assert_eq!(alerts_sent(&post), [8, 9, 10, 11]);
    }

    #[test]
    fn the_urgent_ones_go_first() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        for number in 0..8 {
            mails.add(&change(1 + i64::from(number), number, Warning));
        }
        settle(&mut mails, &post);
        // An end, then warnings, then a critical one, in the order of their coming.
        mails.add(&change(20, 0, Clear));
        for number in 10..18 {
            mails.add(&change(20 + i64::from(number), number, Warning));
        }
        mails.add(&change(50, 20, Critical));
        mails.send(0, &post);
        assert_eq!(alerts_sent(&post), [20, 10, 11, 12, 13, 14, 15, 16]);
        // a letter arrives when it is asked for the second time
        mails.collect();
        mails.collect();
        mails.send(0, &post);
        assert_eq!(alerts_sent(&post), [17, 0]);
    }

    #[test]
    fn more_at_once_while_many_wait() {
        let (post, mut mails) = (Notes::default(), Mails::new(BTreeMap::new()));
        for number in 0..100 {
            mails.add(&change(1 + i64::from(number), number, Warning));
        }
        mails.send(0, &post);
        assert_eq!(alerts_sent(&post).len(), 32);
        assert_eq!(settle(&mut mails, &post).len(), 68);
    }
}
