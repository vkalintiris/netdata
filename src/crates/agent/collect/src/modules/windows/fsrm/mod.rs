// SPDX-License-Identifier: GPL-3.0-or-later
//! The quotas of File Server Resource Manager, and the Function `fsrm-quotas`. They are asked through WMI, which can take
//! minutes to connect, so a thread asks that nobody waits for long.

use std::{io, path::Path, sync::Arc, time::Duration, time::Instant};

use super::Env;
#[cfg(windows)]
use super::ModuleDef;
use crate::modules::common::probe::{Call, Prober, Wait};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, Value, dim};

mod function;
#[cfg(windows)]
mod windows;

pub use function::Published;
#[cfg(windows)]
pub(super) use function::register;
#[cfg(windows)]
pub(super) const MODULE: ModuleDef = windows::MODULE;

/// How long a tick waits for the answer.
const PATIENCE: Duration = Duration::from_secs(5);
/// An answer that takes longer is given up, and another thread asks the next time.
const LONGEST_ANSWER: Duration = Duration::from_secs(180);
/// The threads that WMI may hold for ever.
const HELPERS: usize = 4;
/// The longest pause after failures in a row.
const LONGEST_PAUSE: Duration = Duration::from_secs(600);
/// The most of a path that an id has room for, so that the id of the chart stays within 1200 bytes with its hash.
const PATH_IN_ID: usize = 1165;

/// One quota as `MSFT_FSRMQuota` has it. A number that it does not tell is a gap.
#[derive(Clone, Debug, Default)]
struct Quota {
    path: String,
    template: String,
    description: String,
    /// Bytes, as `size` and `peak`.
    usage: Option<u64>,
    size: Option<u64>,
    peak: Option<u64>,
    disabled: Option<bool>,
    soft_limit: Option<bool>,
    matches_template: Option<bool>,
}

/// Who is asked for the quotas.
trait Source: Send + Sync {
    /// All of them, or an error: a part of the list would end the charts of the rest.
    fn quotas(&self) -> io::Result<Vec<Quota>>;
}

fn read(source: &dyn Source, _: &Path) -> io::Result<Vec<Quota>> {
    source.quotas()
}

static COUNT: [ChartDef<usize>; 1] = [ChartDef {
    type_id: "fsrm",
    id: "quotas",
    family: "quotas",
    title: "FSRM quotas",
    units: "quotas",
    priority: 21354,
    dims: &[dim("quotas").absolute(|count: &usize| (*count as u64).into())],
    ..ChartDef::LINE
}];

const CHART: ChartDef<Quota> = ChartDef {
    type_id: "fsrm",
    family: "quotas",
    ..ChartDef::LINE
};

static CHARTS: [ChartDef<Quota>; 2] = [
    ChartDef {
        id: "quota_{}_space",
        context: "fsrm.quota_space",
        title: "FSRM quota space",
        units: "bytes",
        priority: 21355,
        dims: &[
            dim("used").absolute(|q: &Quota| Value::or_gap(q.usage)),
            dim("peak").absolute(|q: &Quota| Value::or_gap(q.peak)),
            dim("limit").absolute(|q: &Quota| Value::or_gap(q.size)),
        ],
        ..CHART
    },
    ChartDef {
        id: "quota_{}_state",
        context: "fsrm.quota_state",
        title: "FSRM quota state",
        units: "status",
        priority: 21356,
        dims: &[
            dim("disabled").absolute(|q: &Quota| Value::or_gap(q.disabled)),
            dim("soft_limit").absolute(|q: &Quota| Value::or_gap(q.soft_limit)),
            dim("matches_template").absolute(|q: &Quota| Value::or_gap(q.matches_template)),
        ],
        ..CHART
    },
];

/// The hash tells apart paths that are the same after the change of characters that ids cannot have.
fn instance(quota: &Quota) -> Instance {
    let path = &quota.path;
    let hash = twox_hash::XxHash3_64::oneshot(path.as_bytes());
    let visible = &path[..path.floor_char_boundary(PATH_IN_ID)];
    Instance::new(format!("{visible}_{hash:016x}"))
        .sanitized()
        .label("path", path)
        .label("template", &quota.template)
}

/// A quota that was seen.
struct Seen {
    charts: Charts<Quota>,
    template: String,
}

impl crate::Device for Seen {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

struct Fsrm {
    prober: Prober<dyn Source>,
    /// The question that has no answer yet.
    pending: Option<(Call<Vec<Quota>>, Instant)>,
    /// Nothing is asked before this; it grows with each failure in a row.
    next_try: Duration,
    longest_answer: Duration,
    pause: Duration,
    every: u32,
    is_failing: bool,
    count: Charts<usize>,
    table: Table<Quota>,
    quotas: Devices<String, Seen>,
    env: Env,
}

impl Fsrm {
    fn new(env: &Env, source: Arc<dyn Source>, every: u32) -> Self {
        Self {
            prober: Prober::new(source, env.stop().clone(), HELPERS),
            pending: None,
            next_try: Duration::ZERO,
            longest_answer: LONGEST_ANSWER,
            pause: Duration::ZERO,
            every,
            is_failing: false,
            count: env.table(&COUNT).charts(Instance::default()),
            table: env.table(&CHARTS),
            quotas: Devices::default(),
            env: env.clone(),
        }
    }

    /// The answer, if it comes in time.
    fn ask(&mut self, patience: Duration) -> Option<io::Result<Vec<Quota>>> {
        let (call, since) = match self.pending.take() {
            Some(pending) => pending,
            None => (self.prober.call(Path::new(""), read)?, Instant::now()),
        };
        match call.wait(Instant::now() + patience) {
            Wait::Done(answer, _) => Some(answer),
            Wait::Late(_) if since.elapsed() >= self.longest_answer => {
                Some(Err(io::ErrorKind::TimedOut.into()))
            }
            Wait::Late(call) => {
                self.pending = Some((call, since));
                None
            }
            Wait::Unasked => None,
        }
    }

    fn publish(&mut self, cx: &Cx<'_>, quotas: Vec<Quota>) -> Result<(), Failure> {
        let Self {
            table,
            quotas: seen,
            ..
        } = self;
        seen.scan(|seen| {
            for quota in &quotas {
                let new = || Seen {
                    charts: table.charts(instance(quota)),
                    template: quota.template.clone(),
                };
                let one = seen.visit(&quota.path, new);
                // another template was put on the directory
                if one.template != quota.template {
                    one.template.clone_from(&quota.template);
                    one.charts.set_instance(instance(quota));
                }
                one.charts.update(cx, quota);
            }
            Ok::<(), Failure>(())
        })?;
        self.count.update(cx, &quotas.len());
        let published = &self.env.shared().fsrm_quotas;
        published.put(self.every, quotas);
        Ok(())
    }
}

impl Module for Fsrm {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let now = cx.tick.uptime;
        if now < self.next_try {
            return Ok(());
        }
        match self.ask(PATIENCE) {
            Some(Ok(quotas)) => {
                self.pause = Duration::ZERO;
                if std::mem::take(&mut self.is_failing) {
                    tracing::info!("the FSRM quotas are read again");
                }
                self.publish(cx, quotas)
            }
            // a gap and not a zero, and a role that is not there is asked seldom
            Some(Err(error)) => {
                let first = Duration::from_secs(self.every.into());
                self.pause = (self.pause * 2).clamp(first, LONGEST_PAUSE.max(first));
                self.next_try = now + self.pause;
                if !std::mem::replace(&mut self.is_failing, true) {
                    tracing::error!("cannot read the FSRM quotas: {error}");
                }
                Ok(())
            }
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
