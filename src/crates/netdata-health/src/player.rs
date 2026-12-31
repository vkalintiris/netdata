// SPDX-License-Identifier: GPL-3.0-or-later
//! The player of the scenarios, see `tests/health-engine/README.md`. It takes the place of the collectors, the children, METASYNC and
//! Cloud, and moves the clock. The health thread is the real one: where it would sleep, the player plays the scenario until the time of
//! the next round. What the engine reads and decides meanwhile is in the trace, see `trace.rs`.
//!
//! The player belongs to the thread that runs it, which is the health thread too. Other threads and C ask what is in atomics and locks.

mod ask;
mod cloud;
mod nodes;
mod step;

use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead as _, BufReader};
use std::os::unix::ffi::OsStringExt as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::abort;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use netdata_agent::{clock as agent_clock, play, services};
use netdata_database::meta::probe;
use netdata_health_engine::files;

pub use ask::before_change;
pub(crate) use cloud::{ask_later, is_online as is_cloud_online, pause, send as send_to_cloud};

use self::ask::Askers;
use self::cloud::Cloud;
use self::nodes::Nodes;
use self::step::Step;
use crate::configuration::HealthD;
use crate::entry::{agent, clock, terminated};
use crate::{log, messages, others, page, round, settings, trace};

const SECOND_US: u64 = 1_000_000;

/// A second that comes again after the clock was set back starts so much later than the last time.
const NOT_YET_SEEN_US: u64 = 10_000;

/// Why some steps fail.
const NO_PROMQL: &str = "this Agent has no PromQL";

/// Pages of a database without a limit.
const MOST_PAGES: i64 = i32::MAX as i64 - 1;

/// A scenario is played.
static IS_ON: AtomicBool = AtomicBool::new(false);
/// Its seconds take a second each, and the monotonic clock goes on by itself.
static IS_REAL: AtomicBool = AtomicBool::new(false);
/// METASYNC saves only when a step says so.
static DECIDES_SCANS: AtomicBool = AtomicBool::new(false);

thread_local! {
    static PLAYER: RefCell<Option<Player>> = const { RefCell::new(None) };
}

/// Starts a thread of the scenario. A panic there ends the Agent at once, as one in the engine does: nobody may look at the thread's end.
fn spawn(work: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    thread::spawn(|| {
        if catch_unwind(AssertUnwindSafe(work)).is_err() {
            abort();
        }
    })
}

struct Player {
    directory: Vec<u8>,
    scenario: BufReader<File>,
    line: usize,
    /// The first step.
    start: Step,
    time_of_day_us: u64,
    monotonic_us: u64,
    /// How often a step set the clock back.
    set_back: u64,
    run: Option<Run>,
    /// Ends the Agent after some time.
    stop: Option<JoinHandle<()>>,
    /// The last step of each of these kinds.
    promql: Option<Step>,
    free_when_told: Option<Step>,
    when_told: Option<Step>,
    nodes: Nodes,
    cloud: Cloud,
    askers: Askers,
    /// Where the database is kept after the run.
    saves_to: Option<PathBuf>,
    has_metasync: bool,
}

/// A step `run` that is played.
struct Run {
    step: Step,
    /// Those that were played, and those that come.
    second: i64,
    left: i64,
}

fn with_player<T>(work: impl FnOnce(&mut Player) -> T) -> T {
    PLAYER.with(|player| work(player.borrow_mut().as_mut().expect("a scenario is open")))
}

pub(crate) fn is_on() -> bool {
    IS_ON.load(Ordering::Acquire)
}

/// Whether a second takes a second: not in a scenario that waits for no time.
pub(crate) fn has_real_time() -> bool {
    !is_on() || IS_REAL.load(Ordering::Acquire)
}

pub(crate) fn decides_scans() -> bool {
    DECIDES_SCANS.load(Ordering::Acquire)
}

/// Reads the first step of a scenario. It says when the Agent starts, so this comes before anything else of the Agent.
pub(crate) fn open(directory: &[u8]) -> Result<(), String> {
    let name = [directory, b"/scenario.jsonl"].concat();
    let shown = String::from_utf8_lossy(&name);
    let file = File::open(files::as_path(&name));
    let mut scenario =
        BufReader::new(file.map_err(|error| format!("cannot read {shown}: {error}"))?);
    let mut line = 0;
    let start = read_step(&mut scenario, &mut line);
    let start = start.filter(|step| step.text("do").as_deref() == Some(c"start"));
    let start = start.ok_or_else(|| format!("the first step of {shown} has to be 'start'"))?;

    let mut player = Player {
        directory: directory.into(),
        scenario,
        line,
        time_of_day_us: 0,
        monotonic_us: 0,
        set_back: 0,
        run: None,
        stop: None,
        promql: None,
        free_when_told: None,
        when_told: None,
        nodes: Nodes::default(),
        cloud: Cloud::default(),
        askers: Askers::default(),
        saves_to: None,
        has_metasync: start.member("metasync").is_some(),
        start,
    };
    let at = player.start.integer("at", 1_700_000_000);
    player.set_clocks(at as u64 * SECOND_US, 86_400 * SECOND_US);
    play::begin(player.start.integer("history", 3600) as i32);
    PLAYER.with(|place| place.replace(Some(player)));
    Ok(())
}

/// Plays the scenario that is open, in an Agent that has nothing but its own host.
pub(crate) fn run() -> Result<(), String> {
    with_player(Player::begin)?;
    round::run();
    with_player(Player::end)
}

/// Plays the scenario until this time, in place of a sleep of the health thread. Returns false when it is over.
pub(crate) fn wait(time: i64) -> bool {
    if !has_real_time() {
        messages::wait_for_all();
    }
    with_player(|player| player.play_until(time))
}

/// The message of an alert with this name goes out: plays the steps that wait for it.
pub(crate) fn told(alert: &[u8]) {
    if is_on() {
        with_player(|player| player.told(alert));
    }
}

/// The Agent ends without a word. What follows is for the run after it.
fn crash(saves_to: Option<&Path>) -> ! {
    if let Some(path) = saves_to {
        let _ = probe::save(path);
    }
    play::crash()
}

/// `None` at the end of the scenario.
fn read_step(scenario: &mut BufReader<File>, line: &mut usize) -> Option<Step> {
    let mut text = Vec::new();
    loop {
        text.clear();
        if scenario
            .read_until(b'\n', &mut text)
            .expect("the scenario is read")
            == 0
        {
            return None;
        }
        *line += 1;
        if !matches!(text[0], b'\n' | b'#') {
            return Some(Step::new(*line, &text));
        }
    }
}

impl Player {
    fn set_clocks(&mut self, time_of_day_us: u64, monotonic_us: u64) {
        (self.time_of_day_us, self.monotonic_us) = (time_of_day_us, monotonic_us);
        // each look moves the clock on, so a second that comes again starts where it was not yet
        play::set_clocks(
            time_of_day_us + self.set_back * NOT_YET_SEEN_US,
            monotonic_us,
        );
    }

    fn path(&self, name: &[u8]) -> Vec<u8> {
        [&self.directory[..], b"/", name].concat()
    }

    fn path_of(&self, name: &[u8]) -> PathBuf {
        OsString::from_vec(self.path(name)).into()
    }

    // The begin and the end.

    fn begin(&mut self) -> Result<(), String> {
        play::prepare(&terminated(&self.directory));
        settings::switch(true);
        let own = agent().own_host();
        crate::entry::Pinned::of_host(&own).of.life.switch(true);
        let start = self.start.clone();
        if !trace::open(&self.directory, start.is("same_numbers")) {
            return Err("cannot write the trace".into());
        }
        self.nodes.add_own(&own);
        IS_ON.store(true, Ordering::Release);

        self.nodes.label(&start);
        let state = self.path_of(b"state.db");
        let decides_scans = start.text("metasync").as_deref() == Some(c"steps");
        DECIDES_SCANS.store(decides_scans, Ordering::Release);
        let (is_file, is_restart) = (start.is("file"), start.is("restart"));
        if is_file && !play::open_database() {
            return Err("cannot open the database".into());
        }
        if is_restart && !is_file {
            probe::load(&state).map_err(|error| format!("cannot read state.db: {error}"))?;
        }
        if start.is("save") {
            cloud::save_at_crash(&state);
            self.saves_to = Some(state);
        }
        if self.has_metasync {
            play::start_metasync();
        }

        play::load_health();
        self.save_waiting();
        // the tests look for it. It is not in the trace, which is the same as that of the C engine
        eprintln!("alert engine: rust");
        trace::settings(is_restart);
        trace::rules();
        play::load_alerts_d();
        if let Some(others) = others::get()
            && start.is("pause")
        {
            others.pause();
        }
        Ok(())
    }

    fn end(&mut self) -> Result<(), String> {
        self.askers.stop();
        self.cloud.run_threads(false);
        if let Some(others) = others::get() {
            others.stop();
        }
        let is_told_to_end = self.stop.is_some();
        if let Some(stop) = self.stop.take() {
            stop.join().expect("the thread that ends the Agent");
        }
        if self.has_metasync {
            play::stop_metasync();
        }

        trace::saved();
        trace::forget_all();
        play::end(false);
        self.nodes.free_alerts();
        // an Agent that is told to end leaves the scripts that still run, with their entries
        let held = netdata_health_engine::log::memory();
        assert!(
            is_told_to_end || held == 0,
            "{held} bytes of the log are still held"
        );
        IS_ON.store(false, Ordering::Release);
        if let Some(state) = &self.saves_to {
            probe::save(state).map_err(|error| format!("cannot write state.db: {error}"))?;
        }
        trace::close();
        play::finish();
        Ok(())
    }

    // The time.

    fn play_until(&mut self, time: i64) -> bool {
        trace::states();
        trace::tell("sleep", |record| record.integer("until", time));

        while ((self.time_of_day_us / SECOND_US) as i64) < time {
            let ends = services::agent_ends();
            if !ends && let Some(run) = self.run.take() {
                self.run = self.play_second(run);
                continue;
            }

            let step = (!ends).then(|| read_step(&mut self.scenario, &mut self.line));
            let Some(step) = step.flatten() else {
                trace::data();
                return false;
            };
            self.play(&step);
            self.save_waiting();
        }

        trace::data();
        true
    }

    /// Without METASYNC this is the one that saves what waits.
    fn save_waiting(&self) {
        if !self.has_metasync {
            log::save_waiting(false);
        }
    }

    /// The clock moves, then the charts that are due collect. Returns what is left of the step.
    fn play_second(&mut self, mut run: Run) -> Option<Run> {
        let is_real = IS_REAL.load(Ordering::Acquire);
        if is_real {
            thread::sleep(Duration::from_secs(1));
        } else if cloud::has_threads() {
            // they do some rounds in each second
            thread::sleep(Duration::from_millis(2));
        }
        let monotonic_us = match is_real {
            true => agent_clock::monotonic_us(),
            false => self.monotonic_us + SECOND_US,
        };
        self.set_clocks(self.time_of_day_us + SECOND_US, monotonic_us);
        let now = (self.time_of_day_us / SECOND_US) as i64;

        self.nodes.collect(&run.step, run.second, now);
        // a thread of the Agent does this every second; without it a host never counts as online, and health leaves it out
        for (_, host) in self.nodes.each() {
            host.post_process_contexts();
        }
        self.ask_promql();
        if !cloud::has_threads()
            && let Some(others) = others::get()
        {
            others.tick();
        }
        self.cloud.push();

        run.second += 1;
        run.left -= 1;
        (run.left > 0).then_some(run)
    }

    fn set_real(&mut self, is_real: bool) {
        if IS_REAL.swap(is_real, Ordering::AcqRel) != is_real {
            play::let_clock_go(is_real);
            self.monotonic_us = agent_clock::monotonic_us();
        }
    }

    /// The queries of the last step `promql`, at this second and with the data that an alert sees now.
    fn ask_promql(&self) {
        let Some(step) = &self.promql else {
            return;
        };
        let now = clock();
        if now % step.integer("every", 1) != 0 {
            return;
        }
        for (number, query) in step.list("queries").iter().enumerate() {
            let answer = play::query(&step::text_of(query), now);
            let answer = answer.unwrap_or_else(|| step.fail(NO_PROMQL));
            trace::tell("promql", |record| {
                record.integer("now", now);
                record.integer("query", number as i64);
                record.json("answer", &answer);
            });
        }
    }

    // The steps.

    fn told(&mut self, alert: &[u8]) {
        let is_for = |step: &mut Step| step.text_or("alert", c"").to_bytes() == alert;
        if let Some(told) = self.when_told.take_if(is_for) {
            for step in told.steps("steps") {
                self.play(&step);
            }
        }
        if let Some(step) = self.free_when_told.take_if(is_for) {
            self.nodes.free_chart(&step);
        }
    }

    fn play(&mut self, step: &Step) {
        let kind = step.text_or("do", c"");
        match kind.to_bytes() {
            b"run" => {
                self.run = Some(Run {
                    step: step.clone(),
                    second: 0,
                    left: step.integer("n", 1),
                });
                self.set_real(step.is("real"));
            }

            b"chart" => self.nodes.make_chart(step),
            b"label" => self.nodes.label_chart(step),
            b"obsolete" => self.nodes.retire_chart(step),
            b"free" => self.nodes.free_chart(step),
            b"hold" => self.nodes.hold_chart(step),
            b"let_go" => self.nodes.let_go(step),
            b"variable" => self.nodes.set_variable(step),

            b"node" => self.nodes.add(step),
            b"connect" => self.nodes.connect(step),
            b"disconnect" => self.nodes.disconnect(step),
            b"remove_node" => self.nodes.remove(step),
            b"archive" => self.nodes.archive(step),
            b"load_nodes" => play::load_archived_hosts(),
            b"labels" => self.nodes.label(step),
            b"timezone" => self.nodes.set_timezone(step),
            b"online" => {
                let is_online = step.is_or_says_nothing("on");
                self.nodes.host_of(step).set_online(is_online);
            }
            // what the database knows of a node is not read yet, as after a start
            b"unread" => {
                let is_unread = step.is_or_says_nothing("on");
                self.nodes.host_of(step).set_loaded(!is_unread);
            }

            b"free_when_told" => self.free_when_told = Some(step.clone()),
            b"when_told" => self.when_told = Some(step.clone()),
            b"when_changed" => ask::ask_when_changed(step),
            b"switch" => switch(step),
            b"silence" => ask::silence(step),
            b"file" => self.change_file(step),
            b"reload" => {
                trace::tell("reload", |record| record.integer("now", clock()));
                play::reload_alerts();
                trace::rules();
            }
            // as `netdatacli reload-alerts`
            b"reload_alerts" => {
                let problems = play::load_alerts_d().unwrap_or_else(|| step.fail(NO_PROMQL));
                trace::tell("reload_alerts", |record| {
                    record.integer("now", clock());
                    record.text("problems", problems);
                });
            }

            b"metasync" => self.save_with_metasync(step),
            b"database" => self.change_database(step),
            b"log" => trace::log(),
            b"expression" => play_expression(step),
            b"promql" => self.promql = Some(step.clone()),
            b"end_queries" => {
                if !play::end_queries() {
                    step.fail(NO_PROMQL);
                }
            }
            b"cloud" => self.cloud.play(step, &self.nodes),
            b"get" => ask::get(step, &self.nodes),
            b"tool" => ask::call_tool(step),
            b"ask" => self.askers.play(step),

            // other work of the Agent makes health wait
            b"busy" => play::make_health_wait(step.is("on")),
            b"suspend" => {
                let seconds = step.integer("seconds", 0);
                self.set_back += u64::from(seconds < 0);
                let sleep_us = seconds.wrapping_mul(SECOND_US as i64);
                // each look moves this clock on, and it never goes back
                let monotonic_us = agent_clock::monotonic_us();
                self.set_clocks(
                    self.time_of_day_us.wrapping_add_signed(sleep_us),
                    monotonic_us,
                );
            }
            b"stop" => {
                let after = Duration::from_millis(step.integer("after_ms", 0) as u64);
                self.stop = Some(spawn(move || {
                    thread::sleep(after);
                    play::end(true);
                }));
            }
            b"crash" => crash(self.saves_to.as_deref()),
            b"memory" => write_memory(step),
            _ => step.fail(format_args!("unknown step {kind:?}")),
        }
    }

    /// Changes a file, or without a text deletes it. The engine sees that of an alert file at the next reload.
    fn change_file(&self, step: &Step) {
        let directory = step.text_or("in", c"health.d");
        let name = step.text_or("name", c"");
        let path = self.path(&[directory.to_bytes(), b"/", name.to_bytes()].concat());
        let path = files::as_path(&path);
        let is_done = match step.text("text") {
            Some(text) => fs::write(&path, text.to_bytes()),
            // a scenario puts a directory in the place of a file that shall not open
            None if path.is_dir() => fs::remove_dir(&path),
            None => fs::remove_file(&path),
        };
        if let Err(error) = is_done {
            step.fail(format_args!("{}: {error}", path.display()));
        }
    }

    /// What the database refuses from now on, SQL to run in it, or a part of the statements that the trace shall have.
    fn change_database(&self, step: &Step) {
        let run = |file: Option<&Path>, sql: &str| {
            if let Err(error) = probe::run(file, sql) {
                step.fail(format_args!("{sql:?}: {error}"));
            }
        };
        if let Some(part) = step.text("watch") {
            let part = part.to_string_lossy().into_owned();
            let look = move |sql: &str| {
                if sql.contains(&part) {
                    trace::tell("statement", |record| record.integer("now", clock()));
                }
            };
            return probe::before_each(Some(Arc::new(look)));
        }
        if let Some(sql) = step.text("sql") {
            // the database of `alerts.d` has another connection of its own, as in the Agent
            let is_other = step.text("in").as_deref() == Some(c"alerts.d");
            let file = is_other.then(|| self.path_of(b"cache/alerts.db"));
            // SQLite knows only the real time
            let sql = sql
                .to_string_lossy()
                .replace("unixepoch()", &clock().to_string());
            return run(file.as_deref(), &sql);
        }

        let refuses = step.text_or("refuses", c"");
        let most = match refuses.to_bytes() {
            // as on a full disk
            b"growth" => pages_of_database(),
            _ => MOST_PAGES,
        };
        run(None, &format!("PRAGMA max_page_count = {most}"));
        let refuses_writes = match refuses.to_bytes() {
            b"writes" => "PRAGMA query_only = 1",
            _ => "PRAGMA query_only = 0",
        };
        run(None, refuses_writes);
    }

    fn save_with_metasync(&mut self, step: &Step) {
        if !self.has_metasync {
            step.fail("this run has no METASYNC");
        }
        trace::tell("metasync", |record| record.integer("now", clock()));
        play::run_metasync();
        self.nodes.forget_what_is_gone();
    }
}

/// A user switches an alert off or on in the dashboard.
fn switch(step: &Step) {
    let (name, is_on) = (step.text_or("alert", c""), step.is("on"));
    let is_done = page::switch::<HealthD>(name.to_bytes(), is_on);
    trace::tell("switched", |record| {
        record.text("alert", name.to_bytes());
        // refused for an alert that does not exist, or has no rule to switch on
        if is_done {
            record.integer("on", is_on);
        }
        record.integer("now", clock());
    });
}

fn pages_of_database() -> i64 {
    let [[pages]] = probe::numbers("PRAGMA page_count", &[])[..] else {
        panic!("the size of the database is one number");
    };
    pages
}

/// Parses, prints and evaluates an expression that belongs to no alert.
fn play_expression(step: &Step) {
    trace::tell("expression", |record| {
        record.text("text", step.text_or("text", c"").to_bytes());
        for key in ["constants", "values"] {
            if let Some(json) = step.json(key) {
                record.json(key, &json);
            }
        }
        trace::write_expression(record, &step.whole_json());
    });
}

/// Only the difference between two such steps says something: what repeats must not need more each time.
fn write_memory(step: &Step) {
    // equal texts are in memory once, so one that is not released may need nothing more
    let users = play::users_of_texts();
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let resident = status.lines().find_map(|line| line.strip_prefix("VmRSS:"));
    let resident = resident.and_then(|line| line.trim().strip_suffix(" kB")?.parse::<i64>().ok());
    let Some(kilobytes) = resident else {
        step.fail("cannot read the memory of the process");
    };
    trace::tell("memory", |record| {
        record.integer("bytes", kilobytes * 1024);
        record.integer("users_of_texts", users as i64);
    });
}
