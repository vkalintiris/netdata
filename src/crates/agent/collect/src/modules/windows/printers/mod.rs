// SPDX-License-Identifier: GPL-3.0-or-later
//! The printers and their jobs. The print spooler is asked on a thread that nobody waits for long, as a connection to a
//! server that does not answer can hang: the charts get gaps then.

use std::{
    ffi::{OsStr, OsString},
    io,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use nd_text::{
    SimplePattern,
    pattern::{PrefixMode, Separators},
};

#[cfg(windows)]
use super::ModuleDef;
use super::{Env, names};
use crate::modules::common::probe::{Call, Prober, Wait};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, Value, dim};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) const MODULE: ModuleDef = windows::MODULE;

const DEFAULT_MAX: i64 = 100;
/// How long a tick waits for the spooler before it leaves a gap.
const PATIENCE: Duration = Duration::from_secs(5);

/// A job, with `JOB_STATUS_*` and whether the driver describes its state in words.
#[derive(Clone, Copy, Debug)]
struct Job {
    status: u32,
    has_status_text: bool,
}

/// What the spooler says of one printer.
struct State {
    /// `PRINTER_STATUS_*`.
    status: u32,
    queued: u32,
    /// Empty without being asked for when nothing is queued.
    jobs: io::Result<Vec<Job>>,
}

/// What a module asks the spooler.
trait Spooler: Send + Sync {
    /// The names of the printers, local ones and connections.
    fn names(&self) -> io::Result<Vec<OsString>>;
    /// None when the printer is not there any more.
    fn printer(&self, name: &OsStr) -> io::Result<Option<State>>;
}

/// The spooler and what the options want of it.
struct Asked {
    spooler: Box<dyn Spooler>,
    monitored: SimplePattern,
    max: usize,
}

/// The printers that are monitored, each with what could be read of it.
type Answer = Vec<(String, io::Result<Option<State>>)>;

fn read(asked: &Asked, _: &Path) -> io::Result<Answer> {
    let mut printers: Vec<(String, OsString)> = asked
        .spooler
        .names()?
        .into_iter()
        .map(|name| (name.to_string_lossy().into_owned(), name))
        .filter(|(text, _)| !text.is_empty() && asked.monitored.matches(text))
        .collect();
    if printers.len() > asked.max {
        // which ones are left out must not depend on the order of Windows
        printers.sort_by_cached_key(|(text, _)| (text.to_ascii_lowercase(), text.clone()));
        printers.truncate(asked.max);
    }
    let ask = |(text, name): (String, OsString)| (text, asked.spooler.printer(&name));
    Ok(printers.into_iter().map(ask).collect())
}

// The flags of a printer.
const PAUSED: u32 = 0x1;
const ERROR: u32 = 0x2;
const PENDING_DELETION: u32 = 0x4;
const PAPER_JAM: u32 = 0x8;
const PAPER_OUT: u32 = 0x10;
const MANUAL_FEED: u32 = 0x20;
const PAPER_PROBLEM: u32 = 0x40;
const OFFLINE: u32 = 0x80;
const IO_ACTIVE: u32 = 0x100;
const BUSY: u32 = 0x200;
const PRINTING: u32 = 0x400;
const OUTPUT_BIN_FULL: u32 = 0x800;
const NOT_AVAILABLE: u32 = 0x1000;
const WAITING: u32 = 0x2000;
const PROCESSING: u32 = 0x4000;
const INITIALIZING: u32 = 0x8000;
const WARMING_UP: u32 = 0x1_0000;
const TONER_LOW: u32 = 0x2_0000;
const NO_TONER: u32 = 0x4_0000;
const PAGE_PUNT: u32 = 0x8_0000;
const USER_INTERVENTION: u32 = 0x10_0000;
const OUT_OF_MEMORY: u32 = 0x20_0000;
const DOOR_OPEN: u32 = 0x40_0000;
const SERVER_UNKNOWN: u32 = 0x80_0000;
const POWER_SAVE: u32 = 0x100_0000;
const SERVER_OFFLINE: u32 = 0x200_0000;
const DRIVER_UPDATE_NEEDED: u32 = 0x400_0000;

// The flags of a job.
const JOB_PAUSED: u32 = 0x1;
const JOB_ERROR: u32 = 0x2;
const JOB_DELETING: u32 = 0x4;
const JOB_SPOOLING: u32 = 0x8;
const JOB_PRINTING: u32 = 0x10;
const JOB_OFFLINE: u32 = 0x20;
const JOB_PAPEROUT: u32 = 0x40;
const JOB_PRINTED: u32 = 0x80;
const JOB_BLOCKED_DEVQ: u32 = 0x200;
const JOB_USER_INTERVENTION: u32 = 0x400;

/// The states of a printer, in the order of the dimensions, which is that of `Win32_Printer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Other,
    Unknown,
    Idle,
    Printing,
    Warmup,
}

/// Several flags can be set at once: problems count before all others. Without a flag that tells, the first job does.
fn status(flags: u32, first_job: Option<&Job>) -> Status {
    const PROBLEMS: u32 = PAUSED
        | ERROR
        | PENDING_DELETION
        | PAPER_JAM
        | PAPER_OUT
        | MANUAL_FEED
        | PAPER_PROBLEM
        | OFFLINE
        | OUTPUT_BIN_FULL
        | TONER_LOW
        | NO_TONER
        | PAGE_PUNT
        | USER_INTERVENTION
        | OUT_OF_MEMORY
        | DOOR_OPEN
        | SERVER_OFFLINE;
    let by_flags = [
        (PROBLEMS, Status::Other),
        (NOT_AVAILABLE | SERVER_UNKNOWN, Status::Unknown),
        (IO_ACTIVE | BUSY | PRINTING | PROCESSING, Status::Printing),
        (INITIALIZING | WARMING_UP, Status::Warmup),
        (WAITING | POWER_SAVE, Status::Idle),
    ];
    if let Some((_, status)) = by_flags.iter().find(|(of, _)| flags & of != 0) {
        return *status;
    }
    let Some(job) = first_job else {
        return Status::Idle;
    };
    let stopped = JOB_PAUSED | JOB_ERROR | JOB_DELETING | JOB_OFFLINE | JOB_PAPEROUT | JOB_PRINTED;
    if job.has_status_text {
        Status::Unknown
    } else if job.status & stopped != 0 {
        Status::Other
    } else if job.status & (JOB_SPOOLING | JOB_PRINTING) != 0 {
        Status::Printing
    } else if job.status == 0 {
        // it waits its turn, and nothing prints or fails
        Status::Idle
    } else {
        Status::Unknown
    }
}

/// The states of a job, in the order of the dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobState {
    Error,
    Degraded,
    Ok,
    Queued,
    Unknown,
}

fn job_state(flags: u32) -> JobState {
    let degraded =
        JOB_PAUSED | JOB_OFFLINE | JOB_PAPEROUT | JOB_BLOCKED_DEVQ | JOB_USER_INTERVENTION;
    let ok = JOB_DELETING | JOB_SPOOLING | JOB_PRINTING | JOB_PRINTED;
    if flags & JOB_ERROR != 0 {
        JobState::Error
    } else if flags & degraded != 0 {
        JobState::Degraded
    } else if flags & ok != 0 {
        JobState::Ok
    } else if flags == 0 {
        JobState::Queued
    } else {
        JobState::Unknown
    }
}

/// One printer in one sample.
struct Sample {
    queued: u32,
    flags: u32,
    /// None when the jobs could not be read.
    status: Option<Status>,
    jobs: Option<[u32; 5]>,
}

impl Sample {
    fn new(state: &State) -> Self {
        let jobs = state.jobs.as_ref().ok();
        let count = |jobs: &Vec<Job>| {
            let mut counts = [0; 5];
            for job in jobs {
                counts[job_state(job.status) as usize] += 1;
            }
            counts
        };
        Self {
            queued: state.queued,
            flags: state.status,
            status: jobs.map(|jobs| status(state.status, jobs.first())),
            jobs: jobs.map(count),
        }
    }
    fn flag(&self, flag: u32) -> Value {
        Value::from(self.flags & flag != 0)
    }
    fn is(&self, status: Status) -> Value {
        Value::or_gap(self.status.map(|now| now == status))
    }
    fn jobs(&self, state: JobState) -> Value {
        Value::or_gap(self.jobs.map(|counts| counts[state as usize]))
    }
}

const CHART: ChartDef<Sample> = ChartDef {
    type_id: "printer",
    family: "printers",
    ..ChartDef::LINE
};

static CHARTS: [ChartDef<Sample>; 4] = [
    ChartDef {
        id: "printer_{}_jobs",
        context: "windows.printer_jobs",
        title: "Printer queued jobs",
        units: "jobs",
        priority: 25500,
        dims: &[dim("queued").absolute(|p: &Sample| p.queued.into())],
        ..CHART
    },
    ChartDef {
        id: "printer_{}_status",
        context: "windows.printer_status",
        title: "Printer status",
        units: "status",
        priority: 25501,
        dims: &[
            dim("other").absolute(|p: &Sample| p.is(Status::Other)),
            dim("unknown").absolute(|p: &Sample| p.is(Status::Unknown)),
            dim("idle").absolute(|p: &Sample| p.is(Status::Idle)),
            dim("printing").absolute(|p: &Sample| p.is(Status::Printing)),
            dim("warmup").absolute(|p: &Sample| p.is(Status::Warmup)),
        ],
        ..CHART
    },
    ChartDef {
        id: "printer_{}_problems",
        context: "windows.printer_problems",
        title: "Printer problems",
        units: "status",
        priority: 25502,
        dims: &[
            dim("paused").absolute(|p: &Sample| p.flag(PAUSED)),
            dim("error").absolute(|p: &Sample| p.flag(ERROR)),
            dim("pending_deletion").absolute(|p: &Sample| p.flag(PENDING_DELETION)),
            dim("paper_jam").absolute(|p: &Sample| p.flag(PAPER_JAM)),
            dim("paper_out").absolute(|p: &Sample| p.flag(PAPER_OUT)),
            dim("manual_feed").absolute(|p: &Sample| p.flag(MANUAL_FEED)),
            dim("paper_problem").absolute(|p: &Sample| p.flag(PAPER_PROBLEM)),
            dim("offline").absolute(|p: &Sample| p.flag(OFFLINE)),
            dim("output_bin_full").absolute(|p: &Sample| p.flag(OUTPUT_BIN_FULL)),
            dim("toner_low").absolute(|p: &Sample| p.flag(TONER_LOW)),
            dim("no_toner").absolute(|p: &Sample| p.flag(NO_TONER)),
            dim("page_punt").absolute(|p: &Sample| p.flag(PAGE_PUNT)),
            dim("user_intervention").absolute(|p: &Sample| p.flag(USER_INTERVENTION)),
            dim("out_of_memory").absolute(|p: &Sample| p.flag(OUT_OF_MEMORY)),
            dim("door_open").absolute(|p: &Sample| p.flag(DOOR_OPEN)),
            dim("server_offline").absolute(|p: &Sample| p.flag(SERVER_OFFLINE)),
            dim("driver_update_needed").absolute(|p: &Sample| p.flag(DRIVER_UPDATE_NEEDED)),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "printer",
        id: "printer_{}_job_status",
        context: "windows.printer_job_status",
        family: "printers",
        title: "Printer jobs by status",
        units: "jobs",
        priority: 25503,
        dims: &[
            dim("error").absolute(|p: &Sample| p.jobs(JobState::Error)),
            dim("degraded").absolute(|p: &Sample| p.jobs(JobState::Degraded)),
            dim("ok").absolute(|p: &Sample| p.jobs(JobState::Ok)),
            dim("queued").absolute(|p: &Sample| p.jobs(JobState::Queued)),
            dim("unknown").absolute(|p: &Sample| p.jobs(JobState::Unknown)),
        ],
        ..ChartDef::STACKED
    },
];

/// A printer that was seen.
struct Seen {
    charts: Charts<Sample>,
    /// What the log was told of the last error.
    error: Option<String>,
}

impl crate::Device for Seen {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

struct Printers {
    prober: Prober<Asked>,
    /// The question that has no answer yet.
    pending: Option<Call<Answer>>,
    is_silent: bool,
    error: Option<String>,
    table: Table<Sample>,
    printers: Devices<String, Seen>,
}

impl Printers {
    fn new(env: &Env, spooler: Box<dyn Spooler>) -> Self {
        let options = env.options();
        let monitored = names::patterns(&options.text("printers to monitor", "*"));
        let max = options.number("max monitored printers", DEFAULT_MAX);
        let asked = Asked {
            spooler,
            monitored: SimplePattern::new(
                monitored,
                Separators::Set(",|"),
                PrefixMode::Exact,
                false,
            ),
            max: usize::try_from(max).unwrap_or(DEFAULT_MAX as usize),
        };
        Self {
            // one thread: a spooler that hangs holds no more
            prober: Prober::new(Arc::new(asked), env.stop().clone(), 1),
            pending: None,
            is_silent: false,
            error: None,
            table: env.table(&CHARTS),
            printers: Devices::default(),
        }
    }

    /// The answer of the spooler, if it comes in time.
    fn ask(&mut self, patience: Duration) -> Option<io::Result<Answer>> {
        let call = match self.pending.take() {
            Some(call) => call,
            None => self.prober.call(Path::new(""), read)?,
        };
        match call.wait(Instant::now() + patience) {
            Wait::Done(answer, _) => {
                if std::mem::take(&mut self.is_silent) {
                    tracing::info!("the print spooler answers again");
                }
                Some(answer)
            }
            Wait::Late(call) => {
                self.pending = Some(call);
                if !std::mem::replace(&mut self.is_silent, true) {
                    tracing::error!("the print spooler does not answer");
                }
                None
            }
            Wait::Unasked => None,
        }
    }

    fn publish(&mut self, cx: &Cx<'_>, answer: Answer) -> Result<(), Failure> {
        let Self {
            table, printers, ..
        } = self;
        printers.scan(|printers| {
            for (name, state) in answer {
                let new = || {
                    let instance = Instance::new(names::with_hash(&name)).sanitized();
                    Seen {
                        charts: table.charts(instance.label("printer", &name)),
                        error: None,
                    }
                };
                let seen = printers.visit(&name, new);
                // the jobs may fail while the rest is read
                let error = match &state {
                    Ok(Some(state)) => state.jobs.as_ref().err(),
                    Ok(None) => None,
                    Err(error) => Some(error),
                };
                let error = error.map(ToString::to_string);
                if error != seen.error {
                    if let Some(error) = &error {
                        tracing::error!("cannot read the printer '{name}': {error}");
                    }
                    seen.error = error;
                }
                if let Ok(Some(state)) = state {
                    seen.charts.update(cx, &Sample::new(&state));
                }
            }
            Ok(())
        })
    }
}

impl Module for Printers {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        match self.ask(PATIENCE) {
            // a spooler that fails or is stopped says nothing about the printers
            Some(Err(error)) => {
                let error = error.to_string();
                if self.error.as_ref() != Some(&error) {
                    tracing::error!("cannot list the printers: {error}");
                    self.error = Some(error);
                }
                Ok(())
            }
            Some(Ok(answer)) => {
                self.error = None;
                self.publish(cx, answer)
            }
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
