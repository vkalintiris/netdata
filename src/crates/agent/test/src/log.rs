// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    fmt::{Debug, Write},
    mem::take,
    sync::{Arc, Mutex, OnceLock},
};

use tracing_core::{
    Dispatch, Event, Field, Metadata, Subscriber, dispatcher,
    field::Visit,
    span::{Attributes, Id, Record},
};

/// What is logged with `tracing`, each line as `LEVEL message name=value name=value`. What spans say is not in it.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    /// The log of the whole process from now on. Only for a test in a process of its own, such as in [`alone!`](crate::alone).
    #[track_caller]
    pub fn of_this_process() -> Self {
        let log = Self::default();
        let lines = log.clone();
        let each = Dispatch::new(Each(move |line| lines.add(line)));
        dispatcher::set_global_default(each).expect("no other log in this process");
        log
    }

    /// The log of `work`, without what its other threads say.
    pub fn of_this_thread<T>(work: impl FnOnce(&Self) -> T) -> T {
        let log = Self::default();
        let lines = log.clone();
        on_each_line(move |line| lines.add(line), || work(&log))
    }

    fn add(&self, line: String) {
        self.0.lock().expect("the lines").push(line);
    }

    /// All lines until now.
    pub fn lines(&self) -> Vec<String> {
        self.0.lock().expect("the lines").clone()
    }

    /// The lines since the last time.
    pub fn take(&self) -> Vec<String> {
        take(&mut self.0.lock().expect("the lines"))
    }
}

/// Calls `told` with each line that this thread logs in `work`, where it is logged: what `told` waits for, `work` waits for.
pub fn on_each_line<T>(
    told: impl Fn(String) + Send + Sync + 'static,
    work: impl FnOnce() -> T,
) -> T {
    // while `tracing` knows of only one log, a thread without it that comes first to a line turns this line off for all
    static ANOTHER: OnceLock<Dispatch> = OnceLock::new();
    ANOTHER.get_or_init(|| Dispatch::new(Each(drop)));
    dispatcher::with_default(&Dispatch::new(Each(told)), work)
}

struct Each<F>(F);

impl<F: Fn(String) + Send + Sync + 'static> Subscriber for Each<F> {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn event(&self, event: &Event<'_>) {
        let mut line = Line(event.metadata().level().to_string());
        event.record(&mut line);
        self.0(line.0);
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let written = match field.name() {
            "message" => write!(self.0, " {value:?}"),
            name => write!(self.0, " {name}={value:?}"),
        };
        written.expect("a value that can be shown");
    }
}
