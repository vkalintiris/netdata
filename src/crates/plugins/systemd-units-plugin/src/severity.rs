// SPDX-License-Identifier: GPL-3.0-or-later
//! How much attention each unit needs, and the order of the units that follows from it.

use crate::unit::{Kind, Unit};

/// The row severities of the dashboard, the least important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Severity {
    Debug,
    Normal,
    Notice,
    Warning,
    Critical,
}

impl Severity {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Normal => "normal",
            Self::Notice => "notice",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

/// What one state of a unit says about the unit.
#[derive(Debug, Clone, Copy)]
enum Verdict {
    /// Nothing to add.
    Fine,
    /// At rest: a unit with nothing else to say fades out.
    Idle,
    /// At least this severity.
    AtLeast(Severity),
}

const NOTICE: Verdict = Verdict::AtLeast(Severity::Notice);
const WARNING: Verdict = Verdict::AtLeast(Severity::Warning);
const CRITICAL: Verdict = Verdict::AtLeast(Severity::Critical);

/// The severity of a unit: its load state gives where it starts and how high it may go, and then
/// its active, freezer and sub states add to it. States unknown to this list are warnings.
pub(crate) fn severity(unit: &Unit) -> Severity {
    let (start, limit) = match unit.load_state.as_str() {
        "error" | "bad-setting" => (Severity::Critical, Severity::Critical),
        "not-found" => (Severity::Notice, Severity::Notice),
        "loaded" => (Severity::Normal, Severity::Critical),
        "merged" | "masked" | "stub" => (Severity::Debug, Severity::Debug),
        _ => (Severity::Warning, Severity::Critical),
    };
    let verdicts = [
        active_verdict(&unit.active_state),
        freezer_verdict(unit.properties.freezer_state.as_deref()),
        unit.kind()
            .map_or(WARNING, |kind| sub_verdict(kind, &unit.sub_state)),
    ];
    verdicts
        .into_iter()
        .fold(start, |severity, verdict| match verdict {
            Verdict::Fine => severity,
            Verdict::Idle if severity == Severity::Normal => Severity::Debug.min(limit),
            Verdict::Idle => severity,
            Verdict::AtLeast(wanted) => severity.max(wanted.min(limit)),
        })
}

fn active_verdict(state: &str) -> Verdict {
    match state {
        "active" => Verdict::Fine,
        "inactive" => Verdict::Idle,
        "maintenance" => NOTICE,
        "failed" => CRITICAL,
        _ => WARNING,
    }
}

/// Without the property there is no freezer.
fn freezer_verdict(state: Option<&str>) -> Verdict {
    match state {
        None | Some("running") => Verdict::Fine,
        Some(_) => WARNING,
    }
}

fn sub_verdict(kind: Kind, state: &str) -> Verdict {
    use Kind::*;
    match (kind, state) {
        (Service, "running" | "exited")
        | (Mount, "mounted")
        | (Swap, "active")
        | (Socket, "running" | "listening")
        | (Target | Slice, "active")
        | (Device, "plugged")
        | (Automount | Timer | Path, "waiting" | "running")
        | (Scope, "running") => Verdict::Fine,

        (_, "dead") | (Service, "dead-before-auto-restart") => Verdict::Idle,

        (Service | Mount | Swap | Socket | Automount | Timer | Path | Scope, "failed")
        | (Service, "failed-before-auto-restart") => CRITICAL,

        (
            Service,
            "condition"
            | "start-pre"
            | "start"
            | "start-post"
            | "reload"
            | "reload-signal"
            | "reload-notify"
            | "dead-resources-pinned"
            | "cleaning",
        )
        | (Mount, "mounting" | "mounting-done" | "remounting" | "unmounting" | "cleaning")
        | (Swap, "activating" | "activating-done" | "deactivating" | "cleaning")
        | (Socket, "start-pre" | "start-chown" | "start-post" | "stop-pre" | "stop-post")
        | (Device, "tentative")
        | (Scope, "abandoned" | "start-chown") => NOTICE,

        _ => WARNING,
    }
}

/// The `priority` value of each unit: ascending, it gives the most severe units first, those of
/// equal severity by type, and those of one type by name, without regard to case.
pub(crate) fn priorities(units: &[Unit], severities: &[Severity]) -> Vec<u64> {
    let mut by_name: Vec<usize> = (0..units.len()).collect();
    by_name.sort_by_cached_key(|&i| units.get(i).map(|unit| unit.id.to_ascii_lowercase()));
    let mut name_rank = vec![0u64; units.len()];
    for (rank, i) in (0u64..).zip(by_name) {
        if let Some(slot) = name_rank.get_mut(i) {
            *slot = rank;
        }
    }

    // One more than the types, for names of a type that is not known.
    const KINDS: u64 = Kind::Scope as u64 + 2;
    let count = units.len() as u64;
    units
        .iter()
        .zip(severities)
        .zip(name_rank)
        .map(|((unit, &severity), name_rank)| {
            let severity_rank = Severity::Critical as u64 - severity as u64;
            let kind = unit.kind().map_or(KINDS - 1, |kind| kind as u64);
            (severity_rank * KINDS + kind) * count + name_rank
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit::Properties;
    use Severity::*;

    fn unit(id: &str, load: &str, active: &str, sub: &str) -> Unit {
        Unit {
            id: id.to_string(),
            load_state: load.to_string(),
            active_state: active.to_string(),
            sub_state: sub.to_string(),
            ..Unit::default()
        }
    }

    #[test]
    fn states_give_the_severity() {
        let cases = [
            ("a.service", "loaded", "active", "running", Normal),
            ("a.service", "loaded", "active", "exited", Normal),
            ("a.service", "loaded", "inactive", "dead", Debug),
            ("a.service", "loaded", "failed", "failed", Critical),
            ("a.service", "loaded", "activating", "auto-restart", Warning),
            ("a.service", "loaded", "activating", "start-pre", Warning),
            ("a.service", "loaded", "active", "reload", Notice),
            ("a.service", "loaded", "active", "something-new", Warning),
            ("a.service", "not-found", "inactive", "dead", Notice),
            ("a.service", "not-found", "failed", "failed", Notice),
            ("a.service", "masked", "failed", "failed", Debug),
            ("a.service", "error", "inactive", "dead", Critical),
            ("a.service", "bad-setting", "active", "running", Critical),
            ("a.service", "surprise", "active", "running", Warning),
            ("a.mount", "loaded", "active", "mounted", Normal),
            ("a.mount", "loaded", "activating", "mounting", Warning),
            ("a.socket", "loaded", "active", "listening", Normal),
            ("a.device", "loaded", "active", "plugged", Normal),
            ("a.device", "loaded", "active", "tentative", Notice),
            ("a.timer", "loaded", "active", "waiting", Normal),
            ("a.timer", "loaded", "active", "elapsed", Warning),
            ("a.target", "loaded", "inactive", "dead", Debug),
            ("a.scope", "loaded", "active", "abandoned", Notice),
            ("a.newkind", "loaded", "active", "running", Warning),
        ];
        for (id, load, active, sub, expected) in cases {
            let got = severity(&unit(id, load, active, sub));
            assert_eq!(got, expected, "{id} {load} {active} {sub}");
        }
    }

    #[test]
    fn a_frozen_unit_is_a_warning() {
        let mut frozen = unit("a.service", "loaded", "active", "running");
        frozen.properties = Properties {
            freezer_state: Some("frozen".to_string()),
            ..Properties::default()
        };
        assert_eq!(severity(&frozen), Warning);
        frozen.properties.freezer_state = Some("running".to_string());
        assert_eq!(severity(&frozen), Normal);
    }

    #[test]
    fn priority_orders_by_severity_then_type_then_name() {
        let units = [
            unit("b.service", "loaded", "active", "running"),
            unit("A.service", "loaded", "active", "running"),
            unit("z.mount", "loaded", "active", "mounted"),
            unit("y.socket", "loaded", "failed", "failed"),
            unit("x.newkind", "loaded", "active", "running"),
        ];
        let severities: Vec<Severity> = units.iter().map(severity).collect();
        let priorities = priorities(&units, &severities);
        let mut order: Vec<&str> = units.iter().map(|unit| unit.id.as_str()).collect();
        order.sort_by_key(|id| {
            units
                .iter()
                .position(|unit| unit.id == *id)
                .map(|i| priorities[i])
        });
        assert_eq!(
            order,
            ["y.socket", "x.newkind", "A.service", "b.service", "z.mount"]
        );
    }
}
