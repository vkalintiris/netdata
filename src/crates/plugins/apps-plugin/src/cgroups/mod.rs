// SPDX-License-Identifier: GPL-3.0-or-later
//! Which container or service the cgroup of a process is.
//!
//! The daemon knows: it names cgroups for its own charts, and answers by path. A thread asks it (see [`client`]), and
//! what it answers is kept here for as long as a process is in the cgroup. The daemon finds new cgroups from time to time,
//! and says with each answer how often it did so. An answer "not yet" is asked again when that number has grown.

use std::{sync::Arc, time::Duration};

use rustc_hash::FxHashMap;

pub mod client;
pub mod describe;
mod kind;

/// The most paths that wait for an answer; the others are asked in a later scan.
const ASKED_MAX: usize = 4096;

/// What the daemon says about one cgroup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Known(Arc<Container>),
    /// The daemon did not look at it yet.
    Later,
    /// It is none that the daemon can name.
    Never,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Container {
    /// One of `netipc::protocol::ORCHESTRATOR_*`.
    pub orchestrator: u16,
    pub name: Box<str>,
    pub labels: Vec<(Box<str>, Box<str>)>,
}

impl Container {
    pub fn label(&self, key: &str) -> Option<&str> {
        let label = self.labels.iter().find(|(known, _)| **known == *key)?;
        Some(&label.1).map(|value| &**value)
    }
}

/// The end of one question.
#[derive(Debug)]
pub struct Answered {
    pub paths: Vec<Arc<str>>,
    pub outcome: Outcome,
}

#[derive(Debug)]
pub enum Outcome {
    /// One answer for each path, and how often the daemon had looked for cgroups.
    Answers(u64, Vec<Answer>),
    /// No answer in time, or none that makes sense.
    Failed,
    /// The daemon is gone; another may count anew.
    Lost,
}

#[derive(Debug)]
struct Entry {
    answer: Answer,
    /// The count that came with the answer; zero when there was none.
    generation: u64,
    asked: bool,
}

/// Numbers for the charts about the plugin.
#[derive(Clone, Copy, Debug, Default)]
pub struct Work {
    pub known: u64,
    pub later: u64,
    pub never: u64,
    pub forgotten: u64,
}

/// The cgroups that processes are in, by path.
#[derive(Debug, Default)]
pub struct Cgroups {
    entries: FxHashMap<Arc<str>, Entry>,
    /// The highest count of an answer.
    generation: u64,
    asked: usize,
    pub work: Work,
}

/// Processes there are in no container and no service.
pub fn is_host_root(path: &str) -> bool {
    matches!(path, "/" | "/init.scope")
}

impl Cgroups {
    /// The path as it is kept here. A cgroup is known for as long as somebody has this.
    pub fn path(&mut self, path: &str) -> Arc<str> {
        if let Some((path, _)) = self.entries.get_key_value(path) {
            return path.clone();
        }
        let path: Arc<str> = path.into();
        let entry = Entry {
            answer: Answer::Later,
            generation: 0,
            asked: false,
        };
        self.entries.insert(path.clone(), entry);
        path
    }

    pub fn answer(&self, path: &str) -> &Answer {
        self.entries
            .get(path)
            .map_or(&Answer::Later, |entry| &entry.answer)
    }

    /// Drops the cgroups that no process is in any more.
    pub fn forget_unused(&mut self) {
        let before = self.entries.len();
        self.entries
            .retain(|path, entry| entry.asked || Arc::strong_count(path) > 1);
        self.work.forgotten += (before - self.entries.len()) as u64;
    }

    /// The paths to ask now. Each is given once, until [`Self::answered`] is told about it.
    pub fn questions(&mut self) -> Vec<Arc<str>> {
        let mut questions = Vec::new();
        for (path, entry) in &mut self.entries {
            if self.asked >= ASKED_MAX {
                break;
            }
            let new = entry.generation == 0 || self.generation > entry.generation;
            if entry.asked || !new || entry.answer != Answer::Later || is_host_root(path) {
                continue;
            }
            entry.asked = true;
            self.asked += 1;
            questions.push(path.clone());
        }
        questions
    }

    pub fn answered(&mut self, answered: Answered) {
        self.asked = self.asked.saturating_sub(answered.paths.len());
        for path in &answered.paths {
            if let Some(entry) = self.entries.get_mut(path) {
                entry.asked = false;
            }
        }
        match answered.outcome {
            Outcome::Failed => {}
            Outcome::Lost => self.ask_all_again(),
            Outcome::Answers(generation, answers) => {
                // another daemon
                if generation < self.generation {
                    self.ask_all_again();
                }
                self.generation = self.generation.max(generation);
                for (path, answer) in answered.paths.iter().zip(answers) {
                    match answer {
                        Answer::Known(_) => self.work.known += 1,
                        Answer::Later => self.work.later += 1,
                        Answer::Never => self.work.never += 1,
                    }
                    if let Some(entry) = self.entries.get_mut(path) {
                        entry.answer = answer;
                        entry.generation = generation;
                    }
                }
            }
        }
    }

    fn ask_all_again(&mut self) {
        self.generation = 0;
        for entry in self.entries.values_mut() {
            entry.generation = 0;
        }
    }

    pub fn waiting(&self) -> usize {
        self.asked
    }
}

/// How long the daemon is not tried again after it could not be reached.
const RETRY: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;

    fn known(name: &str) -> Answer {
        Answer::Known(Arc::new(Container {
            name: name.into(),
            ..Container::default()
        }))
    }

    fn answer(cgroups: &mut Cgroups, paths: Vec<Arc<str>>, generation: u64, answer: &Answer) {
        let answers = paths.iter().map(|_| answer.clone()).collect();
        let outcome = Outcome::Answers(generation, answers);
        cgroups.answered(Answered { paths, outcome });
    }

    #[test]
    fn a_path_is_asked_once_until_it_is_answered() {
        let mut cgroups = Cgroups::default();
        let path = cgroups.path("/docker/1");
        let _root = (cgroups.path("/"), cgroups.path("/init.scope"));
        let questions = cgroups.questions();
        assert_eq!(questions, std::slice::from_ref(&path));
        assert!(cgroups.questions().is_empty());
        assert_eq!(cgroups.waiting(), 1);

        answer(&mut cgroups, questions, 3, &known("web"));
        assert_eq!(cgroups.answer(&path), &known("web"));
        assert!(cgroups.questions().is_empty());
        assert_eq!((cgroups.waiting(), cgroups.work.known), (0, 1));
    }

    #[test]
    fn not_yet_is_asked_again_when_the_daemon_looked_again() {
        let mut cgroups = Cgroups::default();
        let one = cgroups.path("/one");
        let questions = cgroups.questions();
        answer(&mut cgroups, questions, 3, &Answer::Later);
        assert!(cgroups.questions().is_empty());

        // the answer to another question shows that it did
        let two = cgroups.path("/two");
        let questions = cgroups.questions();
        assert_eq!(questions, [two]);
        answer(&mut cgroups, questions, 4, &Answer::Never);
        assert_eq!(cgroups.questions(), [one]);
    }

    #[test]
    fn a_new_daemon_is_asked_again() {
        let mut cgroups = Cgroups::default();
        let one = cgroups.path("/one");
        let questions = cgroups.questions();
        answer(&mut cgroups, questions, 30, &Answer::Later);
        let two = cgroups.path("/two");
        let questions = cgroups.questions();
        let outcome = Outcome::Lost;
        cgroups.answered(Answered {
            paths: questions,
            outcome,
        });
        let mut questions = cgroups.questions();
        questions.sort();
        assert_eq!(questions, [one, two]);
    }

    #[test]
    fn a_cgroup_without_processes_is_forgotten() {
        let mut cgroups = Cgroups::default();
        let path = cgroups.path("/one");
        let questions = cgroups.questions();
        cgroups.forget_unused();
        assert_eq!(cgroups.entries.len(), 1);
        answer(&mut cgroups, questions, 1, &known("a"));
        drop(path);
        cgroups.forget_unused();
        assert_eq!((cgroups.entries.len(), cgroups.work.forgotten), (0, 1));
    }
}
