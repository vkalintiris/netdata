// SPDX-License-Identifier: GPL-3.0-or-later

//! What was changed, how the Agent did since, and whether to return to the release before.
//!
//! There are two files, because each has one writer. Commands write [`Changes`] before they activate a release, with the
//! store open. The service writes [`History`] before it starts one, and when it learns something about it. A change
//! counts once its release is the active one, so one that was interrupted says nothing.
//!
//! A release that replaces another is on trial until the Agent has run for a while and answers. If it fails too often
//! or does not answer, the service returns to the release before, unless that had the same problem.

use nd_release::{Build, Channel, ReleaseId, Version};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The second time that the Agent ends by itself is no accident.
const MOST_FAILURES: u32 = 2;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    /// The one that made the active release active, if known, and a later one if it was interrupted.
    pub last: Vec<Change>,
    pub hold: Option<Hold>,
    /// Components that came with an update and that nobody decided about yet.
    pub new: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    /// Counts up, so that whoever asked for a change can tell its outcome from that of another.
    pub number: u64,
    /// The release it activates.
    pub release: ReleaseId,
    /// Where to return to if that fails. None if there is no such release, or if an administrator chose this one because
    /// another failed.
    pub back: Option<Back>,
    /// If this change is itself such a return.
    pub failed: Option<Failed>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Back {
    pub release: ReleaseId,
    pub chosen: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failed {
    pub change: u64,
    pub release: ReleaseId,
    pub reason: String,
}

/// The newest release that this system left. Updates leave out all up to it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub version: Version,
    /// Seconds since 1970, from the release.
    pub created: u64,
    pub reason: String,
    /// How often it failed here. After some time the service tries it again: an accident, or somebody who does not want
    /// the update, can look like any failure. With 0 an administrator left it, and it waits for a newer one.
    pub failures: u32,
}

impl Hold {
    fn new(build: Build, reason: String, failures: u32) -> Self {
        Hold {
            version: build.version,
            created: build.created,
            reason,
            failures,
        }
    }

    pub fn build(&self) -> Build {
        Build {
            version: self.version,
            created: self.created,
        }
    }

    /// The versions of another channel are others, and nobody returned from them.
    pub fn covers(&self, build: Build, channel: Channel) -> bool {
        self.version.channel() == channel && build <= self.build()
    }
}

impl Changes {
    /// What the service still knows of a record that was lost.
    pub fn known_from(history: &History) -> Self {
        let last = history.now.iter().map(|now| Change {
            number: now.change,
            release: now.release.clone(),
            back: now.trial.as_ref().and_then(|t| t.back.clone()),
            failed: None,
        });
        Changes {
            last: last.collect(),
            ..Self::default()
        }
    }

    /// The change that made a release the active one.
    pub fn of(&self, active: &ReleaseId) -> Option<&Change> {
        self.last.iter().rev().find(|c| c.release == *active)
    }

    /// Adds a change that is about to be made. Until it is, the one of the active release still counts.
    pub fn add(
        &mut self,
        active: Option<&ReleaseId>,
        release: ReleaseId,
        back: Option<Back>,
        failed: Option<Failed>,
    ) -> u64 {
        let number = self.last.iter().map(|c| c.number).max().unwrap_or(0) + 1;
        let current = active.and_then(|id| self.of(id)).cloned();
        self.last = current.into_iter().collect();
        self.last.push(Change {
            number,
            release,
            back,
            failed,
        });
        number
    }

    /// An administrator returned from this release.
    pub fn left(&mut self, build: Build, reason: String) {
        self.hold = Some(match self.newer_hold(build) {
            Some(newer) => Hold {
                failures: 0,
                ..newer
            },
            None => Hold::new(build, reason, 0),
        });
    }

    /// The service returned from it.
    pub fn failed(&mut self, build: Build, reason: String) {
        let before = self.hold.as_ref().filter(|h| h.build() == build);
        let failures = before.map_or(0, |h| h.failures) + 1;
        self.hold = Some(match self.newer_hold(build) {
            Some(newer) if newer.failures == 0 => newer,
            Some(newer) => Hold {
                failures: newer.failures + 1,
                reason,
                ..newer
            },
            None => Hold::new(build, reason, failures),
        });
    }

    /// What holds back a newer release than this one, and so this one too.
    fn newer_hold(&self, build: Build) -> Option<Hold> {
        let hold = self.hold.clone()?;
        let is_newer = hold.covers(build, build.version.channel()) && hold.build() != build;
        is_newer.then_some(hold)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    /// The release that the service started last.
    pub now: Option<Run>,
    /// The one before, unless that was on trial itself: then the last that was not.
    pub before: Option<Run>,
    /// Releases that nobody needs any more are still there.
    pub prune: bool,
}

/// How the Agent of one release does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub release: ReleaseId,
    /// The number of the change that activated it.
    pub change: u64,
    /// Whether it was started and nothing is known about its end.
    pub running: bool,
    /// How many seconds it took to answer, if it did when it was last found out.
    pub answered: Option<u64>,
    /// How often in a row it ended by itself, or with the system, before it had run for a while.
    pub failures: u32,
    /// Of the last failure.
    pub reason: Option<String>,
    pub trial: Option<Trial>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    pub back: Option<Back>,
}

/// What to do about a failure.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Start it again: it may have been an accident.
    Again,
    Return(Back),
    /// There is nothing better to return to.
    Accept,
}

/// What failed.
#[derive(Clone, Copy, PartialEq)]
enum Failure {
    End,
    Silence,
}

impl History {
    /// To be called and saved before a release is started. Returns whether it was running and nobody saw its end: then
    /// the system lost power or crashed, or the manager was killed, and the release may be the reason.
    pub fn start(&mut self, active: &ReleaseId, change: Option<&Change>) -> bool {
        if let Some(now) = &mut self.now
            && now.release == *active
            && change.is_none_or(|c| c.number == now.change)
        {
            return std::mem::replace(&mut now.running, true);
        }
        let on_trial = self.trial().is_some_and(|t| t.back.is_some());
        let last = self.now.replace(Run {
            release: active.clone(),
            change: change.map_or(0, |c| c.number),
            running: true,
            answered: None,
            failures: 0,
            reason: None,
            trial: change.map(|c| Trial {
                back: c.back.clone(),
            }),
        });
        if !on_trial && last.as_ref().is_some_and(|l| l.release != *active) {
            self.before = last;
        }
        false
    }

    /// The release that runs was left and chosen again before the service saw it.
    pub fn renumber(&mut self, change: &Change) {
        if let Some(now) = &mut self.now {
            now.change = change.number;
        }
    }

    /// The Agent ended by itself, or something ended it. `answered` tells whether it had answered since its start.
    pub fn ended(&mut self, reason: String, answered: bool) -> Verdict {
        let Some(now) = &mut self.now else {
            return Verdict::Accept;
        };
        now.running = false;
        now.failures += 1;
        now.reason = Some(reason);
        if !answered {
            now.answered = None;
        }
        let failures = now.failures;
        match self.back(Failure::End) {
            Some(_) if failures < MOST_FAILURES => Verdict::Again,
            Some(back) => Verdict::Return(back),
            None => Verdict::Accept,
        }
    }

    /// The Agent runs, but does not answer.
    pub fn silent(&mut self, reason: String) -> Verdict {
        if let Some(now) = &mut self.now {
            now.answered = None;
            now.reason = Some(reason);
        }
        self.back(Failure::Silence)
            .map_or(Verdict::Accept, Verdict::Return)
    }

    /// It stopped because somebody asked it to, or it was asked to and nobody may see how that ends.
    pub fn stopped(&mut self) {
        if let Some(now) = &mut self.now {
            now.running = false;
        }
    }

    pub fn answered(&mut self, seconds: u64) {
        if let Some(now) = &mut self.now {
            now.answered = Some(seconds);
        }
    }

    /// The Agent has run for a while.
    pub fn passed(&mut self) {
        if let Some(now) = &mut self.now {
            now.failures = 0;
            now.reason = None;
            self.prune |= now.trial.take().is_some();
        }
    }

    /// The release before cannot be activated.
    pub fn no_way_back(&mut self) {
        if let Some(trial) = self.now.as_mut().and_then(|now| now.trial.as_mut()) {
            trial.back = None;
        }
    }

    /// The release before, unless it had this problem too: then the new one is not the reason.
    fn back(&self, failure: Failure) -> Option<Back> {
        let back = self.trial()?.back.as_ref()?;
        // If it never ran here, nothing speaks against it.
        let before = self.before.as_ref().filter(|b| b.release == back.release);
        let did_better = before.is_none_or(|before| match failure {
            Failure::End => before.failures < MOST_FAILURES,
            Failure::Silence => before.answered.is_some(),
        });
        did_better.then(|| back.clone())
    }

    /// Whether the active release keeps failing, and there is no other to return to. Then only a new one can help.
    pub fn is_stuck(&self) -> bool {
        let fails = |now: &Run| now.failures >= MOST_FAILURES;
        self.now.as_ref().is_some_and(fails) && self.back(Failure::End).is_none()
    }

    /// Whether the active release is on trial, and where to return to.
    pub fn trial(&self) -> Option<&Trial> {
        self.now.as_ref()?.trial.as_ref()
    }
}

#[cfg(test)]
mod tests;
