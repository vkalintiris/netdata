// SPDX-License-Identifier: GPL-3.0-or-later

//! Loses power at every point of every change, and again during the recovery from that.
//!
//! See [`journal`] for what a loss of power does here. Other tests end the process, which loses nothing that was
//! written; only these need the flushes.

use super::*;
use crate::sys::journal::{Image, Journal};
use std::collections::VecDeque;

/// Which of the unflushed changes are lost.
#[derive(Clone, Copy)]
enum Losses {
    /// All, none, each one alone, and all but each one.
    Few,
    /// Every combination of up to ten changes, and a thousand of more.
    Many,
}

impl Losses {
    fn of(self, unflushed: &[usize]) -> BTreeSet<BTreeSet<usize>> {
        let all: BTreeSet<usize> = unflushed.iter().copied().collect();
        let mut losses = BTreeSet::from([BTreeSet::new(), all.clone()]);
        for one in unflushed {
            losses.insert([*one].into());
            losses.insert(&all - &[*one].into());
        }
        let mut add = |bits: u64| {
            let chosen = unflushed.iter().enumerate();
            let lost = chosen.filter(|(i, _)| bits >> (i % 64) & 1 == 1);
            losses.insert(lost.map(|(_, at)| *at).collect());
        };
        match self {
            Losses::Few => {}
            Losses::Many if unflushed.len() <= 10 => (0..1 << unflushed.len()).for_each(add),
            Losses::Many => {
                let mut random = 1;
                for _ in 0..1000 {
                    random ^= random << 13;
                    random ^= random >> 7;
                    random ^= random << 17;
                    add(random);
                }
            }
        }
        losses
    }
}

/// What is in staging is deleted unseen, so images that differ only there are the same.
fn without_staging(mut image: Image) -> Image {
    image.retain(|path, _| !path.starts_with(STAGING) || path.components().count() <= 2);
    image
}

/// What is active, and the releases that were so far.
type State = (Active, Vec<&'static Sample>);

struct Change {
    prepare: Box<dyn Fn(&Path)>,
    change: Box<dyn Fn(&Path)>,
    /// Opens the store after a loss of power.
    reopen: fn(&Path, Version) -> Result<Store>,
    before: State,
    after: State,
    /// What must be true once the change was reported as complete.
    finally: Box<dyn Fn(&Store)>,
    /// The store has an archive before the change that is not as it was installed.
    replaces_archive: bool,
}

impl Change {
    fn new(
        prepare: impl Fn(&Path) + 'static,
        change: impl Fn(&Path) + 'static,
        before: State,
        after: State,
    ) -> Self {
        Change {
            prepare: Box::new(prepare),
            change: Box::new(change),
            reopen: Store::open,
            before,
            after,
            finally: Box::new(|_| {}),
            replaces_archive: false,
        }
    }

    /// A process does the change, or dies at any step of it and another one does it again. Power is lost at any step
    /// of the last one.
    fn survives(&self, losses: Losses) -> usize {
        let mut seen = BTreeSet::new();
        let mut continued = BTreeSet::new();
        for first in 0.. {
            let temp = tempdir();
            let path = temp.path();
            (self.prepare)(path);
            journal::start(path);
            let died = matches!(
                inject(first, Mode::Crash, || (self.change)(path)),
                Outcome::Crashed
            );
            let done_before = if died { journal::len() } else { 0 };
            if died {
                (self.change)(path);
            }
            let journal = journal::stop();
            let mut settled = false;
            for steps in done_before..=journal.len() {
                // Once nothing is left to flush, what the second process does depends only on what it found.
                if died && !settled && journal.is_settled(steps, STAGING) {
                    settled = true;
                    let state = without_staging(journal.image(steps, &BTreeSet::new()));
                    if !continued.insert(state) {
                        break;
                    }
                }
                let complete = steps == journal.len();
                self.lose_power(&journal, steps, complete, losses, &mut seen);
            }
            if !died {
                return seen.len();
            }
        }
        unreachable!()
    }

    fn lose_power(
        &self,
        journal: &Journal,
        steps: usize,
        complete: bool,
        losses: Losses,
        seen: &mut BTreeSet<(bool, Image)>,
    ) {
        let images = |journal: &Journal, steps| -> Vec<Image> {
            let losses = losses.of(&journal.unflushed(steps, STAGING));
            losses
                .iter()
                .map(|lost| without_staging(journal.image(steps, lost)))
                .collect()
        };
        let mut left: VecDeque<Image> = images(journal, steps).into();
        while let Some(image) = left.pop_front() {
            if seen.contains(&(complete, image.clone())) {
                continue;
            }
            // The recovery is cut short too, at each of its steps, and so is the next one, until nothing new comes.
            let recovery = self.recover(&image, complete);
            for steps in 0..=recovery.len() {
                left.extend(images(&recovery, steps));
            }
            seen.insert((complete, image));
        }
    }

    fn recover(&self, image: &Image, complete: bool) -> Journal {
        let temp = tempdir();
        let path = temp.path();
        journal::write(image, path);
        journal::start(path);
        // Once a repair was reported as complete, no other must be needed.
        let reopen = if complete { Store::open } else { self.reopen };
        let store = reopen(path, manager());
        let recovery = journal::stop();
        let store = store.unwrap_or_else(|e| panic!("{e}: {image:#?}"));

        let found = active_in(&store);
        let activated = if found == self.after.0 {
            &self.after.1
        } else {
            assert_eq!(found, self.before.0);
            assert!(!complete, "undone after it was reported as complete");
            &self.before.1
        };
        if complete {
            (self.finally)(&store);
        }
        drop(store);
        assert_releases(path, activated);
        if !self.replaces_archive {
            assert_archives(path);
        }
        // And the change can be made.
        (self.change)(path);
        assert_eq!(active_in(&open(path)), self.after.0);
        assert_invariants(path, &self.after.1);
        recovery
    }
}

fn first_installation(losses: Losses) -> usize {
    let one = &SAMPLES[0];
    Change::new(
        |_| {},
        |path| one.update(&mut open(path), &["plugins"], UPDATE).unwrap(),
        (None, vec![]),
        (one.active(&["plugins"]), vec![one]),
    )
    .survives(losses)
}

fn update(losses: Losses) -> usize {
    let [one, two, _] = &*SAMPLES;
    Change::new(
        |path| one.update(&mut open(path), &["plugins"], UPDATE).unwrap(),
        |path| two.update(&mut open(path), &["plugins"], UPDATE).unwrap(),
        (one.active(&["plugins"]), vec![one]),
        (two.active(&["plugins"]), vec![one, two]),
    )
    .survives(losses)
}

fn rollback(losses: Losses) -> usize {
    let [_, two, three] = &*SAMPLES;
    Change::new(
        |path| {
            let mut store = open(path);
            two.update(&mut store, &[], UPDATE).unwrap();
            three.update(&mut store, &[], UPDATE).unwrap();
        },
        |path| {
            let result = open(path).activate(&two.id(&[]), &set(&[]), back_to(two));
            result.unwrap();
        },
        (three.active(&[]), vec![two, three]),
        (two.active(&[]), vec![two, three]),
    )
    .survives(losses)
}

fn change_of_components(losses: Losses) -> usize {
    let [one, two, _] = &*SAMPLES;
    let mut change = Change::new(
        |path| {
            let mut store = open(path);
            one.update(&mut store, &[], UPDATE).unwrap();
            two.update(&mut store, &[], UPDATE).unwrap();
        },
        |path| two.update(&mut open(path), &["plugins"], UPDATE).unwrap(),
        (two.active(&[]), vec![one, two]),
        (two.active(&["plugins"]), vec![one, two]),
    );
    change.finally = Box::new(|store| {
        assert_eq!(store.rollback_target().unwrap().unwrap().id, one.id(&[]));
    });
    change.survives(losses)
}

/// Components are renamed, merged and end, so the names change with the release.
fn update_of_the_choice(losses: Losses) -> usize {
    let [one, _, three, _] = &*changes::HISTORY;
    let (old, new) = (&["perl", "python"], &["modules"]);
    let mut change = Change::new(
        |path| one.update(&mut open(path), old, UPDATE).unwrap(),
        |path| three.update(&mut open(path), new, UPDATE).unwrap(),
        (one.active(old), vec![one]),
        (three.active(new), vec![one, three]),
    );
    change.finally = Box::new(|store| {
        assert_eq!(store.chosen(&one.id(old)).unwrap(), set(old));
    });
    change.survives(losses)
}

fn rollback_of_the_choice(losses: Losses) -> usize {
    let [one, _, three, _] = &*changes::HISTORY;
    let (old, new) = (&["perl", "python"], &["modules"]);
    let mut change = Change::new(
        |path| {
            let mut store = open(path);
            one.update(&mut store, old, UPDATE).unwrap();
            three.update(&mut store, new, UPDATE).unwrap();
        },
        |path| {
            let mut store = open(path);
            let id = one.id(old);
            let chosen = store.chosen(&id).unwrap();
            store.activate(&id, &chosen, back_to(one)).unwrap();
        },
        (three.active(new), vec![one, three]),
        (one.active(old), vec![one, three]),
    );
    change.finally = Box::new(|store| {
        assert_eq!(store.chosen(&three.id(new)).unwrap(), set(new));
    });
    change.survives(losses)
}

/// The components stay the same.
fn change_of_the_choice(losses: Losses) -> usize {
    let [one, two, ..] = &*changes::HISTORY;
    let mut change = Change::new(
        |path| {
            let mut store = open(path);
            one.update(&mut store, &["go"], UPDATE).unwrap();
            two.update(&mut store, &["docker"], UPDATE).unwrap();
        },
        |path| {
            let names = &["docker", "go"];
            let result = open(path).activate(&two.id(names), &set(names), UPDATE);
            result.unwrap();
        },
        (two.active(&["docker"]), vec![one, two]),
        (two.active(&["docker", "go"]), vec![one, two]),
    );
    change.finally = Box::new(|store| {
        assert_eq!(
            store.rollback_target().unwrap().unwrap().id,
            one.id(&["go"])
        );
        assert_eq!(store.chosen(&one.id(&["go"])).unwrap(), set(&["go"]));
    });
    change.survives(losses)
}

fn removal_of_old_releases(losses: Losses) -> usize {
    let [one, two, three] = &*SAMPLES;
    let state = (three.active(&[]), vec![one, two, three]);
    let mut change = Change::new(
        |path| {
            let mut store = open(path);
            one.update(&mut store, &["plugins"], UPDATE).unwrap();
            two.update(&mut store, &[], UPDATE).unwrap();
            three.update(&mut store, &[], UPDATE).unwrap();
        },
        |path| open(path).prune(&[]).unwrap(),
        state.clone(),
        state,
    );
    change.finally = Box::new(|store| {
        let kept = [two.id(&[]), three.id(&[])];
        assert_eq!(store.releases().unwrap(), kept.into());
    });
    change.survives(losses)
}

/// Without activating it.
fn installation(losses: Losses) -> usize {
    let [one, two, _] = &*SAMPLES;
    let state = (one.active(&[]), vec![one]);
    let mut change = Change::new(
        |path| one.update(&mut open(path), &[], UPDATE).unwrap(),
        |path| _ = two.install(&mut open(path), &["plugins"]).unwrap(),
        state.clone(),
        state,
    );
    change.finally = Box::new(|store| {
        assert!(store.releases().unwrap().contains(&two.id(&["plugins"])));
    });
    change.survives(losses)
}

fn replacement_of_an_archive(losses: Losses) -> usize {
    let [one, two, _] = &*SAMPLES;
    let archive = one.select(&["plugins"]).components()["plugins"].digest;
    let state = (one.active(&["plugins"]), vec![one]);
    let mut change = Change::new(
        move |path| {
            one.update(&mut open(path), &["plugins"], UPDATE).unwrap();
            // The files themselves are shared with the release, which would be damaged too.
            let list = path.join(COMPONENTS).join(archive.hex()).join(FILES);
            fs::write(list, "").unwrap();
        },
        |path| _ = two.install(&mut open(path), &["plugins"]).unwrap(),
        state.clone(),
        state,
    );
    change.replaces_archive = true;
    change.finally = Box::new(move |store| assert!(store.is_reusable(&archive)));
    change.survives(losses)
}

fn repair(losses: Losses, damage: fn(&Path), state: State) -> usize {
    let [one, two, _] = &*SAMPLES;
    let mut change = Change::new(
        move |path| {
            let mut store = open(path);
            one.update(&mut store, &[], UPDATE).unwrap();
            two.update(&mut store, &["plugins"], UPDATE).unwrap();
            drop(store);
            damage(path);
        },
        |path| _ = Store::repair(path, manager()).unwrap(),
        state.clone(),
        state,
    );
    change.reopen = Store::repair;
    change.survives(losses)
}

fn repair_of_the_record(losses: Losses) -> usize {
    let [one, two, _] = &*SAMPLES;
    repair(
        losses,
        |path| fs::remove_file(path.join(STATE)).unwrap(),
        (two.active(&["agent", "plugins"]), vec![one, two]),
    )
}

fn repair_of_the_link(losses: Losses) -> usize {
    let damage: fn(&Path) = |path| {
        fs::remove_file(path.join(CURRENT)).unwrap();
        symlink("releases", path.join(CURRENT)).unwrap();
    };
    let [one, two, _] = &*SAMPLES;
    repair(losses, damage, (None, vec![one, two]))
}

/// The link has the last trace of the active release.
fn repair_of_both(losses: Losses) -> usize {
    let damage: fn(&Path) = |path| {
        fs::remove_file(path.join(STATE)).unwrap();
        let active = fs::canonicalize(path.join(CURRENT)).unwrap();
        fs::remove_dir_all(active.parent().unwrap()).unwrap();
    };
    // The floor is the version of the second then, which is what the third asks for.
    repair(losses, damage, (None, SAMPLES.iter().collect()))
}

macro_rules! changes {
    ($($name:ident,)*) => {
        $(
            #[test]
            fn $name() {
                let images = super::$name(Losses::Few);
                println!("{images} images");
                assert!(images > 4, "{images}");
            }
        )*

        /// Takes minutes.
        #[test]
        #[ignore = "slow"]
        fn with_many_combinations() {
            $(println!("{}: {} images", stringify!($name), super::$name(Losses::Many));)*
        }
    };
}

mod after {
    use super::Losses;

    changes! {
        first_installation,
        update,
        rollback,
        change_of_components,
        update_of_the_choice,
        rollback_of_the_choice,
        change_of_the_choice,
        removal_of_old_releases,
        installation,
        replacement_of_an_archive,
        repair_of_the_record,
        repair_of_the_link,
        repair_of_both,
    }
}

/// The Agent may start as soon as the link was switched, while the process that did it is not finished or has died. What
/// it started from must still be active after a loss of power, or the floor would not protect the data it changed.
#[test]
fn a_started_release_stays_active() {
    let [_, two, three] = &*SAMPLES;
    let mut switched = 0;
    for step in 0.. {
        let temp = tempdir();
        let path = temp.path();
        let mut store = open(path);
        two.update(&mut store, &[], UPDATE).unwrap();
        let id = three.install(&mut store, &[]).unwrap();
        journal::start(path);
        let outcome = inject(step, Mode::Crash, || {
            store.activate(&id, &set(&[]), UPDATE).unwrap()
        });
        let started = active(path);
        let journal = journal::stop();
        for lost in Losses::Many.of(&journal.unflushed(journal.len(), STAGING)) {
            let after = tempdir();
            journal::write(&journal.image(journal.len(), &lost), after.path());
            assert_eq!(active(after.path()), started, "step {step}");
        }
        switched += usize::from(started == Some(id));
        if matches!(outcome, Outcome::Finished(())) {
            break;
        }
    }
    assert!(switched > 2, "{switched}");
}
