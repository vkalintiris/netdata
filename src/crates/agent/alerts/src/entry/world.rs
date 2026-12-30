// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/entry.rs at 5e09cda807.
//! What the engine asks of the daemon while rules run: the rows of queries, and whether what an alert is of is gone.

use super::Alerts;
use crate::{
    Daemon,
    config::DEFAULT_INTERVAL_MS,
    nodes::{Named, Nodes},
    place::{self, LOOK_BACK, Series},
    slow,
};
use netdata_alert_rules::{
    engine::{Data, Engine},
    file::Rule,
    query::{Labels, Query, Row},
};
use netdata_promql_engine::{EngineOptions, storage::Control};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    time::{Duration, Instant},
};

/// The longest time of one query. All rules wait for it, unless [`Alerts::run_slow_apart`] was called and its rule runs often.
pub(super) const QUERY_TIME: Duration = Duration::from_secs(30);

/// The daemon stores 95 so that it reads 95.00000000000001, which is above 95 and looks bad in a message. It keeps about
/// 7 digits of a value, so 15 lose nothing.
fn without_noise(value: f64) -> f64 {
    format!("{value:.14e}").parse().unwrap_or(value)
}

/// The data of the daemon during one run.
pub(super) struct World<'a, D: Daemon> {
    data: nd_promql::Data<'a, D::Catalogue, D::Pages>,
    alerts: &'a Alerts<D>,
    pub(super) nodes: &'a Nodes,
    options: EngineOptions,
    /// When all queries have to be done.
    pub(super) end: Option<Instant>,
    /// When the rules run. None for a trial, and for a query that runs apart.
    pub(super) run_ms: Option<i64>,
    /// The answers of queries that ask only for labels, which alerts of one rule share.
    answers: RefCell<HashMap<String, Rc<Vec<Row>>>>,
    /// The series of the selectors of a query, indexed once: of the first for places, and of all with what is gone.
    selected: Indexes,
    watched: Indexes,
    /// The queries of the engine's rules by their addresses, with the rule of each.
    rules: HashMap<usize, (String, String)>,
    /// The queries of which a rule judges each answer once, those of `expr`, by their addresses.
    readers: HashMap<usize, slow::Reader>,
    /// When the answers that rules got of queries that run apart were asked.
    pub(super) answered: RefCell<HashMap<slow::Reader, i64>>,
    /// How long this run has waited for queries that turned out to take long.
    waited: Cell<Duration>,
    /// How often the rules of these queries run.
    intervals: HashMap<usize, i64>,
    /// Those of rules that do not run.
    blocked: HashSet<usize>,
    /// The last query of a rule that the engine asked for: that rule is at work.
    last: Cell<usize>,
}

/// By the text of the query of a rule.
type Indexes = RefCell<HashMap<String, Rc<Series>>>;

impl<'a, D: Daemon> World<'a, D> {
    pub(super) fn new(
        alerts: &'a Alerts<D>,
        reads: &'a dyn Fn(&[u8]) -> bool,
        nodes: &'a Nodes,
    ) -> Self {
        let daemon = &alerts.daemon;
        Self {
            data: nd_promql::Data::new(
                daemon.catalogue(),
                daemon.pages(),
                reads,
                alerts.options.promql.pin_window_pages,
            ),
            alerts,
            nodes,
            options: alerts.engine_options(),
            end: None,
            run_ms: None,
            answers: RefCell::default(),
            selected: RefCell::default(),
            watched: RefCell::default(),
            rules: HashMap::new(),
            readers: HashMap::new(),
            answered: RefCell::default(),
            waited: Cell::default(),
            intervals: HashMap::new(),
            blocked: HashSet::new(),
            last: Cell::new(0),
        }
    }

    /// Notes the rules of the engine, which is about to run, and leaves out the defective ones.
    pub(super) fn guard(mut self, engine: &Engine, defective: &BTreeSet<(String, String)>) -> Self {
        let intervals = engine
            .groups()
            .iter()
            .flat_map(|group| group.rules.iter().map(|_| group.interval_ms));
        let names = engine.alerts();
        let readers = slow::readers(names.map(|(rule, ..)| (&*rule.name, &*rule.query.text)));
        for (((rule, ..), interval_ms), reader) in engine.alerts().zip(intervals).zip(readers) {
            let main = std::ptr::from_ref(&rule.query) as usize;
            self.readers.insert(main, reader);
            let every_ms = rule.every_ms.unwrap_or(interval_ms);
            let name = (rule.name.clone(), rule.query.text.clone());
            let is_blocked = defective.contains(&name);
            for query in [Some(&rule.query), rule.when.as_ref()]
                .into_iter()
                .flatten()
            {
                let address = std::ptr::from_ref(query) as usize;
                if is_blocked {
                    self.blocked.insert(address);
                }
                self.rules.insert(address, name.clone());
                self.intervals.insert(address, every_ms);
            }
        }
        self
    }

    /// The name and query of the rule that the engine worked on last.
    pub(super) fn last_rule(&self) -> Option<(String, String)> {
        self.rules.get(&self.last.get()).cloned()
    }

    pub(super) fn selected(&self, query: &Query, time_ms: i64) -> Rc<Series> {
        let series = |_: &str| {
            let first = query.selector_texts().into_iter().next();
            Series::new(
                first
                    .map(|one| self.series(&one, time_ms, Self::ask_now))
                    .into_iter()
                    .collect(),
            )
        };
        Self::indexed(&self.selected, query, series)
    }

    fn watched(&self, query: &Query, time_ms: i64) -> Rc<Series> {
        let series = |_: &str| {
            let selectors = query.selector_texts().into_iter();
            // when there is no answer, nothing counts as gone
            let parts = selectors.map(|one| {
                let text = format!("last_over_time({one}[{LOOK_BACK}])");
                self.series(&text, time_ms, Self::rows)
            });
            Series::new(parts.collect())
        };
        Self::indexed(&self.watched, query, series)
    }

    fn indexed(indexes: &Indexes, query: &Query, make: impl FnOnce(&str) -> Series) -> Rc<Series> {
        if let Some(series) = indexes.borrow().get(&query.text) {
            return series.clone();
        }
        let series = Rc::new(make(&query.text));
        indexes
            .borrow_mut()
            .insert(query.text.clone(), series.clone());
        series
    }

    /// Whom a selector finds. Nobody when that fails: the query of the rule then says why.
    fn series(
        &self,
        text: &str,
        time_ms: i64,
        ask: impl Fn(&Self, &Query, i64) -> Result<Vec<Row>, String>,
    ) -> Rc<Vec<Row>> {
        if let Some(rows) = self.answers.borrow().get(text) {
            return rows.clone();
        }
        let query = Query::new(text, self.options);
        let rows = query.and_then(|query| ask(self, &query, time_ms));
        let rows = Rc::new(rows.unwrap_or_default());
        self.answers.borrow_mut().insert(text.into(), rows.clone());
        rows
    }

    /// Without the rows of nodes that are gone or do not run since the query was asked.
    fn still_there(&self, mut rows: Vec<Row>) -> Vec<Row> {
        rows.retain(|row| match self.nodes.named(&row.labels) {
            Named::Node(node) => node.runs,
            Named::Gone => false,
            Named::Unclear | Named::Nobody => true,
        });
        rows
    }

    /// The place of an alert stays what it was at first, so this waits for the answer.
    fn ask_now(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        self.ask(query, time_ms, QUERY_TIME)
    }

    pub(super) fn ask(
        &self,
        query: &Query,
        time_ms: i64,
        limit: Duration,
    ) -> Result<Vec<Row>, String> {
        let end = Instant::now() + limit;
        let control = Control {
            cancellation: self.alerts.stopping.clone(),
            deadline: Some(self.end.map_or(end, |all| end.min(all))),
        };
        // Before the engine has changed anything, so only this rule fails.
        let rows = catch_unwind(AssertUnwindSafe(|| {
            query.rows(&self.data, time_ms, &control)
        }))
        .unwrap_or_else(|_| Err("a defect ended the query".into()));
        self.alerts.counters.query(rows.is_ok());
        let mut rows = rows?;
        for row in &mut rows {
            row.value = without_noise(row.value);
        }
        Ok(rows)
    }
}

impl<D: Daemon> Data for World<'_, D> {
    fn rows(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        let address = std::ptr::from_ref(query) as usize;
        if self.rules.contains_key(&address) {
            self.last.set(address);
            // an error leaves the alerts of the rule as they are
            if self.blocked.contains(&address) {
                return Err("a defect stopped this rule, see the log".into());
            }
        }
        let (Some(patience), Some(run_ms)) = (self.alerts.patience, self.run_ms) else {
            return self.ask_now(query, time_ms);
        };
        let (slow, offset_ms) = (&self.alerts.slow, run_ms - time_ms);
        let every_ms = self.intervals.get(&self.last.get()).copied();
        let every_ms = every_ms.unwrap_or(DEFAULT_INTERVAL_MS).max(1);
        if Duration::from_millis(every_ms.unsigned_abs()) > slow::OFTEN {
            return self.ask_now(query, time_ms);
        }
        let next_due = every_ms - run_ms.rem_euclid(every_ms);
        let next_due = Duration::from_millis(next_due.unsigned_abs());
        let reader = self.readers.get(&address);
        let taken = slow.take(&query.text, offset_ms, reader, run_ms, next_due, patience);
        match taken {
            Some(slow::Taken::Waiting) => return Err(slow::NO_ANSWER.into()),
            Some(slow::Taken::Old) => return Err(slow::NOT_NEW.into()),
            Some(slow::Taken::Answer(answer, at_ms)) => {
                if let Some(reader) = reader {
                    self.answered.borrow_mut().insert(reader.clone(), at_ms);
                }
                return answer.map(|rows| self.still_there(rows));
            }
            None => {}
        }
        // after a start, many queries may take long: they do not each cost the whole patience
        let limit = if self.waited.get() < patience {
            patience
        } else {
            patience / 10
        };
        let start = Instant::now();
        let answer = self.ask(query, time_ms, limit);
        if answer.is_err() && start.elapsed() >= limit {
            self.waited.set(self.waited.get() + start.elapsed());
            slow.add(&query.text, offset_ms);
            return Err(slow::NO_ANSWER.into());
        }
        answer
    }

    fn removed(&self, rule: &Rule, labels: &Labels, time_ms: i64) -> bool {
        let series = self.watched(&rule.query, time_ms);
        place::is_removed(rule, labels, &series, self.nodes, time_ms, |node, chart| {
            self.alerts.daemon.chart(node, chart)
        })
    }
}
