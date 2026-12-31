// SPDX-License-Identifier: GPL-3.0-or-later
//! The three modules of the program: the sensors, the event log, and the chart that says that the plugin works. The
//! first two start a thread that asks the controller, and at each tick make charts of what it has found. All run on one
//! thread, which never waits for the controller.

use std::{cell::RefCell, path::PathBuf, sync::Arc, time::Duration};

use nd_plugin::{
    Charts, Clock, Cx, Env, Failure, Instance, Module, ModuleDef, Output, Start, Tick, Worker,
};

use crate::{
    charts::{AVAILABILITY_CHARTS, EVENT_CHARTS, EventChart, SENSOR_CHARTS, SensorCharts},
    collect::{self, Feed, Health, Silence, Store, Timer},
    ffi::Ipmi,
    options::Options,
    session::Session,
};

/// What the modules and the Function share.
pub struct App {
    pub ipmi: &'static Ipmi,
    pub options: Options,
    pub cache_directory: PathBuf,
    pub store: Store,
    pub output: Arc<Output>,
}

const SENSORS: ModuleDef<App> =
    ModuleDef::new("freeipmi.plugin", "sensors", Start::Module(sensors));
const EVENTS: ModuleDef<App> = ModuleDef::new("freeipmi.plugin", "sel", Start::Module(events));
const AVAILABILITY: ModuleDef<App> = ModuleDef {
    module: "",
    ..ModuleDef::new("freeipmi.plugin", "status", Start::Module(availability))
};

/// The modules to run. The sensors come first: they decide whether the program goes on.
pub fn modules(with_events: bool) -> [ModuleDef<App>; 3] {
    let events = ModuleDef {
        enabled: with_events,
        ..EVENTS
    };
    [SENSORS, events, AVAILABILITY]
}

/// The [`Timer`] of a collection thread.
struct WorkerTimer<'a> {
    worker: &'a Worker,
    clock: RefCell<Option<Clock>>,
}

impl<'a> WorkerTimer<'a> {
    fn new(worker: &'a Worker) -> Self {
        Self {
            worker,
            clock: RefCell::new(None),
        }
    }
}

impl Timer for WorkerTimer<'_> {
    fn now(&self) -> Duration {
        Tick::read(1).uptime
    }
    fn sleep(&self, time: Duration) -> bool {
        self.worker.stop.sleep(time)
    }
    fn next_tick(&self, every: u32) -> bool {
        let mut clock = self.clock.borrow_mut();
        let clock = clock.get_or_insert_with(|| Clock::new(every));
        self.worker.next(clock).is_some()
    }
}

/// Tells the daemon what to do with the plugin, and ends it.
fn end(env: &Env<App>, keyword: &str) {
    env.setup
        .shared
        .output
        .send(format!("{keyword}\n").as_bytes());
    env.stop().set();
}

/// Says when nothing is read any more. A read that hangs ends the program, to be started again: its thread cannot be
/// stopped, and the collectors' own watch does not see it.
fn watch(env: &Env<App>, what: &str, feed: &Feed, silence: &mut Silence, now: Duration) {
    if let Some(taken) = feed.hangs(now) {
        let seconds = taken.as_secs();
        env.end_program(format!("a read of the {what} hangs for {seconds} seconds"));
    } else if let Some(age) = silence.news(feed, now) {
        tracing::warn!(
            "no read of the {what} has finished for {} seconds; nothing is sent until one does",
            age.as_secs()
        );
    }
}

struct SensorsModule {
    env: Env<App>,
    charts: SensorCharts,
    silence: Silence,
}

fn sensors(env: &Env<App>) -> Result<Box<dyn Module>, Failure> {
    let shared = env.clone();
    env.spawn("IPMI[sensors]", move |worker| {
        let app = &shared.setup.shared;
        let mut session = Session::new(app.ipmi, &app.options, &app.cache_directory);
        collect::sensors(
            &mut session,
            &app.store,
            &WorkerTimer::new(worker),
            app.options.sensors_every,
            app.options.sensors_every,
        );
    });
    Ok(Box::new(SensorsModule {
        env: env.clone(),
        charts: SensorCharts::new(env.table(&SENSOR_CHARTS)),
        silence: Silence::default(),
    }))
}

impl Module for SensorsModule {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let sensors = self.env.setup.shared.store.sensors();
        let now = cx.tick.uptime;
        watch(&self.env, "sensors", &sensors.feed, &mut self.silence, now);
        match sensors.feed.health {
            Health::Starting => {}
            Health::Unusable => {
                tracing::error!("the sensors failed to initialize; disabling the plugin");
                end(&self.env, "DISABLE");
            }
            Health::Failed => {
                tracing::error!("the sensors fail repeatedly; ending to be started again");
                end(&self.env, "EXIT");
            }
            Health::Running => {
                if let Some(age) = sensors.feed.starved(now) {
                    tracing::error!(
                        "the sensors have not been read for {} seconds; ending to be started again",
                        age.as_secs()
                    );
                    end(&self.env, "EXIT");
                } else {
                    self.charts.update(cx, &sensors);
                }
            }
        }
        Ok(())
    }
}

/// Nothing is sent about the events, or that the plugin works, before the sensors are read.
fn sensors_run(app: &App) -> bool {
    app.store.sensors().feed.health == Health::Running
}

struct EventsModule {
    env: Env<App>,
    chart: EventChart,
    silence: Silence,
}

fn events(env: &Env<App>) -> Result<Box<dyn Module>, Failure> {
    let shared = env.clone();
    env.spawn("IPMI[sel]", move |worker| {
        let app = &shared.setup.shared;
        let mut session = Session::new(app.ipmi, &app.options, &app.cache_directory);
        collect::events(
            &mut session,
            &app.store,
            &WorkerTimer::new(worker),
            app.options.events_every,
            app.options.sensors_every,
        );
    });
    Ok(Box::new(EventsModule {
        env: env.clone(),
        chart: EventChart::new(&env.table(&EVENT_CHARTS)),
        silence: Silence::default(),
    }))
}

impl Module for EventsModule {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let app = &self.env.setup.shared;
        let running = sensors_run(app);
        let events = app.store.events();
        let now = cx.tick.uptime;
        watch(&self.env, "events", &events.feed, &mut self.silence, now);
        if running {
            self.chart.update(cx, &events);
        }
        Ok(())
    }
}

struct AvailabilityModule {
    env: Env<App>,
    chart: Charts<()>,
}

fn availability(env: &Env<App>) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(AvailabilityModule {
        env: env.clone(),
        chart: env.table(&AVAILABILITY_CHARTS).charts(Instance::default()),
    }))
}

impl Module for AvailabilityModule {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if sensors_run(&self.env.setup.shared) {
            self.chart.update(cx, &());
        }
        Ok(())
    }
}
