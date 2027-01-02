// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;

/// Reads from a list; what is not listed the sensor does not have, and `None` cannot be read.
fn read<'a>(values: &'a [(Role, Option<f64>)]) -> impl FnMut(Role) -> Attribute + 'a {
    |role| match values.iter().find(|(known, _)| *known == role) {
        None => Attribute::Absent,
        Some((_, None)) => Attribute::Unreadable,
        Some((_, Some(value))) => Attribute::Is(*value),
    }
}

fn states(sample: &Sample) -> Vec<&'static str> {
    use State::*;
    [Clear, Warning, Cap, Alarm, Critical, Emergency, Fault]
        .into_iter()
        .filter(|state| sample.can_be(*state))
        .map(State::name)
        .collect()
}

fn state_of(values: &[(Role, Option<f64>)]) -> State {
    Judge::default().evaluate(read(values)).state
}

#[test]
fn limits_and_alarms() {
    use Role::*;
    let sample = Judge::default().evaluate(read(&[
        (Input, Some(50.0)),
        (Max, Some(80.0)),
        (CriticalMax, Some(90.0)),
    ]));
    assert_eq!(sample.state, State::Clear);
    assert_eq!(states(&sample), ["clear", "warning", "critical", "fault"]);

    let at = |input| {
        state_of(&[
            (Input, Some(input)),
            (Max, Some(80.0)),
            (CriticalMax, Some(90.0)),
        ])
    };
    assert_eq!(at(80.0), State::Clear);
    assert_eq!(at(81.0), State::Warning);
    assert_eq!(at(90.0), State::Critical);
    assert_eq!(
        state_of(&[(Input, Some(1.0)), (Min, Some(2.0))]),
        State::Warning
    );
    assert_eq!(
        state_of(&[(Input, Some(2.0)), (CriticalMin, Some(2.0))]),
        State::Critical
    );
    assert_eq!(
        state_of(&[(Input, Some(9.0)), (Cap, Some(8.0))]),
        State::Cap
    );
    assert_eq!(
        state_of(&[(Average, Some(9.0)), (Emergency, Some(9.0))]),
        State::Emergency
    );
    // the driver goes first
    assert_eq!(
        state_of(&[
            (Input, Some(100.0)),
            (CriticalMax, Some(90.0)),
            (MaxAlarm, Some(1.0))
        ]),
        State::Alarm
    );
    assert_eq!(
        state_of(&[(MaxAlarm, Some(1.0)), (Fault, Some(1.0))]),
        State::Fault
    );
    assert_eq!(state_of(&[(Alarm, Some(0.0))]), State::Clear);
}

#[test]
fn a_reading_that_never_worked_is_given_up() {
    let mut judge = Judge::default();
    judge.evaluate(read(&[(Role::Input, None)]));
    let sample = judge.evaluate(read(&[(Role::Input, Some(1.0))]));
    assert_eq!((sample.input, sample.state), (None, State::Clear));
}

#[test]
fn a_reading_is_given_up_after_the_trial_only_if_it_always_failed() {
    let mut judge = Judge::on_trial();
    judge.evaluate(read(&[(Role::Input, None), (Role::Average, None)]));
    judge.evaluate(read(&[(Role::Input, Some(1.0)), (Role::Average, None)]));
    judge.end_trial();
    let sample = judge.evaluate(read(&[
        (Role::Input, Some(2.0)),
        (Role::Average, Some(3.0)),
    ]));
    assert_eq!((sample.input, sample.average), (Some(2.0), None));
}

#[test]
fn a_faulty_sensor_has_no_reading() {
    let mut judge = Judge::default();
    let faulty = [
        (Role::Input, None),
        (Role::Max, Some(1.0)),
        (Role::Fault, Some(1.0)),
    ];
    let sample = judge.evaluate(read(&faulty));
    assert_eq!((sample.input, sample.state), (None, State::Fault));
    // the input was not asked, so it is not given up
    let sample = judge.evaluate(read(&[(Role::Input, Some(5.0)), (Role::Fault, Some(0.0))]));
    assert_eq!(sample.input, Some(5.0));
}

#[test]
fn a_shown_reading_that_fails_is_a_fault() {
    let mut judge = Judge::default();
    let sample = judge.evaluate(read(&[(Role::Input, Some(1.0))]));
    judge.shown(&sample);
    let sample = judge.evaluate(read(&[(Role::Input, None)]));
    assert_eq!(sample.state, State::Fault);
    let sample = judge.evaluate(read(&[(Role::Input, Some(2.0))]));
    assert_eq!((sample.input, sample.state), (Some(2.0), State::Clear));
}

#[test]
fn a_limit_that_fails_is_dropped() {
    let mut judge = Judge::default();
    judge.evaluate(read(&[(Role::Max, None), (Role::Alarm, None)]));
    let sample = judge.evaluate(read(&[
        (Role::Input, Some(5.0)),
        (Role::Max, Some(1.0)),
        (Role::Alarm, Some(1.0)),
    ]));
    assert_eq!(sample.state, State::Clear);
    assert_eq!(states(&sample), ["clear", "fault"]);
}

#[test]
fn each_change_is_told_once() {
    let mut judge = Judge::default();
    let clear = judge.evaluate(read(&[(Role::Alarm, Some(0.0))]));
    assert!(judge.transition(&clear).is_none());
    let raised = judge.evaluate(read(&[(Role::Alarm, Some(1.0))]));
    assert_eq!(judge.transition(&raised).unwrap().0, State::Clear);
    assert!(judge.transition(&raised).is_none());
    assert_eq!(judge.transition(&clear).unwrap().0, State::Alarm);
}
