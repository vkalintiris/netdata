// SPDX-License-Identifier: GPL-3.0-or-later
//! The printers, with a spooler that the test makes up.

use std::{
    collections::BTreeMap,
    sync::{Mutex, mpsc},
};

use super::*;
use crate::MemoryOptions;
use crate::modules::windows::{Collector, Rig, Setup, windows_module};

/// Never started: the rig gets a module with a spooler of its own.
struct Never;

impl Collector for Never {
    fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
        Err(Failure::disable("only in the test"))
    }
}

/// A printer: its flags and the jobs, each with its flags; None for jobs that cannot be read.
type Printer = (u32, Option<Vec<u32>>);

#[derive(Default)]
struct Machine {
    /// None: the spooler is stopped.
    printers: Option<BTreeMap<String, Printer>>,
    /// The listing waits until this answers.
    hold: Option<mpsc::Receiver<()>>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Machine>>);

impl Spooler for Fake {
    fn names(&self) -> io::Result<Vec<OsString>> {
        let hold = nd_base::lock(&self.0).hold.take();
        if let Some(hold) = hold {
            let _ = hold.recv();
        }
        let machine = nd_base::lock(&self.0);
        let printers = machine.printers.as_ref();
        let printers = printers.ok_or_else(|| io::Error::other("the spooler is stopped"))?;
        Ok(printers.keys().map(OsString::from).collect())
    }

    fn printer(&self, name: &OsStr) -> io::Result<Option<State>> {
        let machine = nd_base::lock(&self.0);
        let printers = machine.printers.as_ref();
        let found = printers.and_then(|all| all.get(name.to_str()?));
        Ok(found.map(|(status, jobs)| State {
            status: *status,
            queued: jobs.as_ref().map_or(1, |jobs| jobs.len() as u32),
            jobs: jobs
                .as_ref()
                .map(|jobs| {
                    let job = |status: &u32| Job {
                        status: *status,
                        has_status_text: false,
                    };
                    jobs.iter().map(job).collect()
                })
                .ok_or_else(|| io::Error::other("no jobs")),
        }))
    }
}

impl Fake {
    fn set(&self, printers: &[(&str, Printer)]) {
        let named = |(name, printer): &(&str, Printer)| (name.to_string(), printer.clone());
        nd_base::lock(&self.0).printers = Some(printers.iter().map(named).collect());
    }
}

fn rig(fake: &Fake, options: &[(&str, &str, &str)]) -> Rig {
    let fake = fake.clone();
    let module = windows_module::<Never>("GetPrinters");
    Rig::start_with(
        &module,
        std::path::Path::new(""),
        options.iter().copied(),
        |env| Ok(Box::new(Printers::new(env, Box::new(fake)))),
    )
    .unwrap()
}

fn chart(name: &str, suffix: &str) -> String {
    let id = format!("printer_{}_{suffix}", names::with_hash(name));
    let id = nd_text::sanitize::fix_chart_name(id);
    format!("printer.{}", String::from_utf8_lossy(&id))
}

#[test]
fn a_printer_has_four_charts() {
    let fake = Fake::default();
    fake.set(&[(
        r"\\server\laser 1",
        (PAPER_OUT | OFFLINE, Some(vec![0, JOB_PRINTING, JOB_ERROR])),
    )]);
    let mut rig = rig(&fake, &[]);
    rig.collect().unwrap();

    assert_eq!(rig.recorder.live().len(), 4, "{:?}", rig.recorder.live());
    let value = |suffix, dimension| {
        let chart = rig.recorder.chart(&chart(r"\\server\laser 1", suffix));
        chart.unwrap().value(dimension).unwrap()
    };
    assert_eq!(value("jobs", "queued"), 3);
    assert_eq!(value("status", "other"), 1);
    assert_eq!(value("status", "printing"), 0);
    assert_eq!(value("problems", "paper_out"), 1);
    assert_eq!(value("problems", "offline"), 1);
    assert_eq!(value("problems", "paused"), 0);
    assert_eq!(value("job_status", "queued"), 1);
    assert_eq!(value("job_status", "ok"), 1);
    assert_eq!(value("job_status", "error"), 1);
    assert_eq!(value("job_status", "degraded"), 0);
}

#[test]
fn printers_come_and_go_and_a_stopped_spooler_ends_none() {
    let fake = Fake::default();
    let idle = || (0, Some(Vec::new()));
    fake.set(&[("a", idle()), ("b", (0, None))]);
    let mut rig = rig(&fake, &[]);
    rig.collect().unwrap();
    // b has no status without its jobs
    assert_eq!(rig.recorder.live().len(), 4 + 2);

    nd_base::lock(&fake.0).printers = None;
    rig.after(10).unwrap();
    assert_eq!(rig.recorder.live().len(), 6);
    let jobs = rig.recorder.chart(&chart("a", "jobs")).unwrap();
    assert_eq!((jobs.updates, jobs.obsolete), (1, false));

    fake.set(&[("b", idle())]);
    rig.after(10).unwrap();
    assert_eq!(rig.recorder.live().len(), 4);
    let status = rig.recorder.chart(&chart("b", "status")).unwrap();
    assert_eq!(status.value("idle"), Some(1));
}

#[test]
fn the_options_choose_the_printers() {
    let fake = Fake::default();
    let idle = || (0, Some(Vec::new()));
    fake.set(&[("B", idle()), ("a", idle()), ("c", idle()), ("fax", idle())]);
    let section = "plugin:windows:GetPrinters";
    let options = [
        (section, "printers to monitor", "!fax|*"),
        (section, "max monitored printers", "2"),
    ];
    let mut rig = rig(&fake, &options);
    rig.collect().unwrap();
    let live = rig.recorder.live();
    assert_eq!(live.len(), 8, "{live:?}");
    assert!(rig.recorder.chart(&chart("a", "jobs")).is_some());
    assert!(rig.recorder.chart(&chart("B", "jobs")).is_some());
}

#[test]
fn a_spooler_that_hangs_gives_gaps_and_is_asked_once() {
    let fake = Fake::default();
    fake.set(&[("a", (0, Some(Vec::new())))]);
    let (release, hold) = mpsc::channel();
    nd_base::lock(&fake.0).hold = Some(hold);
    let env = Setup::bare(MemoryOptions::new([]), "".into(), 1);
    let env = env.env(&windows_module::<Never>("GetPrinters"));
    let mut printers = Printers::new(&env, Box::new(fake.clone()));

    assert!(printers.ask(Duration::ZERO).is_none());
    assert!(printers.ask(Duration::ZERO).is_none());
    release.send(()).unwrap();
    let answer = printers.ask(Duration::from_secs(60)).unwrap().unwrap();
    assert_eq!(answer.len(), 1);
}

#[test]
fn problems_count_before_activity_and_jobs_decide_without_flags() {
    let job = |status| Job {
        status,
        has_status_text: false,
    };
    assert_eq!(status(PRINTING | TONER_LOW, None), Status::Other);
    assert_eq!(status(PRINTING | WARMING_UP, None), Status::Printing);
    assert_eq!(status(POWER_SAVE, Some(&job(JOB_ERROR))), Status::Idle);
    assert_eq!(status(DRIVER_UPDATE_NEEDED, None), Status::Idle);
    assert_eq!(status(0, Some(&job(0))), Status::Idle);
    assert_eq!(status(0, Some(&job(JOB_SPOOLING))), Status::Printing);
    assert_eq!(status(0, Some(&job(JOB_PAUSED))), Status::Other);
    assert_eq!(status(0, Some(&job(JOB_BLOCKED_DEVQ))), Status::Unknown);
    assert_eq!(job_state(JOB_PRINTING | JOB_PAPEROUT), JobState::Degraded);
    assert_eq!(job_state(0x100), JobState::Unknown);
}
