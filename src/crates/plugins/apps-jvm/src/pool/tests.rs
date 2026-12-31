// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

fn owner(pid: u32) -> Owner {
    Owner {
        pid,
        start_ticks: 1,
        uid: 1000,
    }
}

fn queued(state: &State) -> Vec<u32> {
    state.queue.iter().map(|o| o.pid).collect()
}

fn lane(activity: Activity) -> LaneView {
    LaneView {
        activity,
        has_reader: true,
    }
}

#[test]
fn a_jvm_not_reached_keeps_its_place() {
    let mut state = State::default();
    let all = [owner(1), owner(2), owner(3), owner(4)];
    state.submit(&all);
    assert_eq!(queued(&state), [1, 2, 3, 4]);
    // two were read; those left come first in the next collection
    state.queue.pop_front();
    state.queue.pop_front();
    state.submit(&all);
    assert_eq!(queued(&state), [3, 4, 1, 2]);
    // and one that is gone leaves the queue
    state.submit(&[owner(1), owner(4)]);
    assert_eq!(queued(&state), [4, 1]);
}

#[test]
fn a_jvm_stays_taken_until_its_reader_has_ended() {
    let now = Instant::now();
    let mut state = State {
        started: LANES,
        ..State::default()
    };
    state.lanes = [
        lane(Activity::Dying(Some(owner(1)))),
        lane(Activity::Reading(owner(2), now)),
    ];
    state.submit(&[owner(1), owner(2), owner(3)]);
    assert_eq!(queued(&state), [3]);
    assert!(state.hangs(owner(1), now));
    assert!(!state.hangs(owner(2), now));
    assert!(state.hangs(owner(2), now + STUCK));
}

#[test]
fn readers_are_lost_when_every_lane_is_stuck() {
    let now = Instant::now();
    let mut state = State {
        started: LANES,
        ..State::default()
    };
    state.lanes = [
        lane(Activity::Reading(owner(1), now)),
        lane(Activity::Dying(Some(owner(2)))),
    ];
    assert_eq!(state.reader(now), ReaderState::Online);
    assert_eq!(state.reader(now + STUCK), ReaderState::Lost);
    state.sleep = true;
    assert_eq!(state.reader(now + STUCK), ReaderState::Offline);
}
