// SPDX-License-Identifier: GPL-3.0-or-later
//! The state of the clock of the kernel, from `adjtimex`.

use crate::{
    ChartDef, Clock, Cx, Dim, Env, Factor, Failure, Instance, ModuleDef, Start, Switch, Value, dim,
    sys::{ClockState, clock_state},
};

pub(in crate::modules) const MODULE: ModuleDef = ModuleDef {
    name: "timex",
    job: "clock check",
    plugin: "timex.plugin",
    module: "",
    master_switch: None,
    switch_section: "plugins",
    enabled: true,
    patience: 0,
    own_section: "plugin:timex",
    thread: "P[timex]",
    start: Start::Loop(start),
    on_end: None,
};

const STA_UNSYNC: i32 = libc::STA_UNSYNC;
const STA_CLOCKERR: i32 = libc::STA_CLOCKERR;

fn has(state: &ClockState, bit: i32) -> Value {
    (state.status & bit != 0).into()
}

/// Microseconds in a millisecond, or nanoseconds.
fn divisor(state: &ClockState) -> i32 {
    if state.status & libc::STA_NANO != 0 {
        1_000_000
    } else {
        1000
    }
}

static CHARTS: [ChartDef<ClockState>; 3] = [
    ChartDef {
        type_id: "system",
        id: "clock_sync_state",
        family: "clock synchronization",
        title: "System Clock Synchronization State",
        units: "state",
        priority: 1100,
        switch: Switch::YesNo("clock synchronization state", true),
        dims: &[dim("state").absolute(|s: &ClockState| s.synchronized.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "system",
        id: "clock_status",
        family: "clock synchronization",
        title: "System Clock Status",
        units: "status",
        priority: 1105,
        switch: Switch::YesNo("clock synchronization state", true),
        dims: &[
            dim("unsync").absolute(|s| has(s, STA_UNSYNC)),
            dim("clockerr").absolute(|s| has(s, STA_CLOCKERR)),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "system",
        id: "clock_sync_offset",
        family: "clock synchronization",
        title: "Computed Time Offset Between Local System and Reference Clock",
        units: "milliseconds",
        priority: 1110,
        switch: Switch::YesNo("time offset", true),
        dims: &[Dim {
            divisor: Factor::Of(divisor),
            ..dim("offset").absolute(|s: &ClockState| s.offset.into())
        }],
        ..ChartDef::LINE
    },
];

fn start(env: &Env) -> Result<crate::Body, Failure> {
    let every = env
        .options()
        .interval("update every", 10, env.setup.update_every);
    let table = env.table(&CHARTS);
    if table.is_all_off() {
        return Err(Failure::disable("no charts to show"));
    }
    Ok(Box::new(move |worker| {
        let mut charts = table.charts(Instance::default());
        let mut clock = Clock::new(every);
        let mut failing = false;
        while let Some(tick) = worker.next(&mut clock) {
            worker.work(tick, |cx: &Cx<'_>| match clock_state() {
                Ok(state) => {
                    failing = false;
                    charts.update(cx, &state);
                }
                Err(error) => {
                    if !std::mem::replace(&mut failing, true) {
                        tracing::error!("cannot get the state of the clock: {error}");
                    }
                }
            });
        }
    }))
}
