// SPDX-License-Identifier: GPL-3.0-or-later
//! A run of the engine from a script: rules, data and times. `tests/prometheus/main.go` runs the same scripts on the rules of
//! Prometheus.
use crate::{
    engine::{Alert, Data, Engine, Message, Reason, Saved},
    file::{self, Rule},
    query::{Labels, Query, Row},
    settings::Level,
    template::{Context, Template},
};
use netdata_promql_engine::{
    EngineOptions,
    storage::{
        self, Control, CursorNext, LabelRef, Provider, QueryProvider, SampleRef, SelectionRequest,
        SeriesSelection, StorageError, TimeBounds, VectorCursor,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Step {
    /// Loads these files in place of those before. The alerts go on.
    Rules {
        files: Vec<(String, String)>,
    },
    /// Adds series. A sample is a time in milliseconds and a value, as text because JSON has no NaN; `stale` ends the series.
    Samples {
        series: Vec<Series>,
    },
    /// The answers of a query at some times, instead of samples to evaluate it on.
    Rows {
        query: String,
        times: Vec<i64>,
        series: Vec<Series>,
    },
    /// All queries fail, or work again.
    Fail {
        on: bool,
    },
    /// What has these labels was taken away on purpose.
    Remove {
        labels: BTreeMap<String, String>,
    },
    /// Forgets everything.
    New,
    /// Saves the state as text and starts again from it. With `at`, the Agent was off until then.
    Restart {
        at: Option<i64>,
    },
    Run {
        at: i64,
    },
    /// Only reads a file.
    Check {
        text: String,
    },
    /// What the alerts of a file ask: for each its expression, its guard, and the guards of its levels, as far as it has them.
    Queries {
        text: String,
    },
    Expand {
        text: String,
        labels: BTreeMap<String, String>,
        value: String,
    },
}

#[derive(Deserialize)]
pub struct Series {
    labels: BTreeMap<String, String>,
    samples: Vec<(i64, String)>,
}

/// The bits of the sample that says that the series has ended, as Prometheus defines them.
const STALE_NAN_BITS: u64 = 0x7ff0_0000_0000_0002;

/// `stale` is that sample.
fn number(text: &str) -> f64 {
    if text == "stale" {
        return f64::from_bits(STALE_NAN_BITS);
    }
    text.parse().expect("a number in a script")
}

#[derive(Default)]
pub struct Replay {
    files: Vec<(String, String)>,
    engine: Option<Engine>,
    world: World,
}

const DEFAULT_INTERVAL_MS: i64 = 60_000;

fn read(files: &[(String, String)], saved: Saved) -> Result<Engine, String> {
    let mut read = Vec::new();
    for (name, text) in files {
        let problems = |problems: Vec<crate::Problem>| {
            let lines: Vec<_> = problems
                .iter()
                .map(|problem| format!("{name}:{problem}"))
                .collect();
            lines.join("\n")
        };
        read.push((
            name.clone(),
            file::parse(text, EngineOptions::default()).map_err(problems)?,
        ));
    }
    Ok(Engine::new(read, Vec::new(), DEFAULT_INTERVAL_MS, saved))
}

impl Replay {
    fn load(&mut self, saved: Saved) -> Value {
        match read(&self.files, saved) {
            Ok(engine) => {
                let answer = json!({ "override_problems": engine.override_problems() });
                self.engine = Some(engine);
                answer
            }
            Err(error) => json!({ "error": error }),
        }
    }

    pub fn step(&mut self, step: Step) -> Value {
        match step {
            Step::Rules { files } => {
                let before = std::mem::replace(&mut self.files, files);
                let saved = self.engine.as_ref().map(Engine::save).unwrap_or_default();
                let answer = self.load(saved);
                if answer.get("error").is_some() {
                    self.files = before;
                }
                answer
            }
            Step::Samples { series } => {
                for series in series {
                    let samples = series
                        .samples
                        .iter()
                        .map(|(time, value)| (*time, number(value)));
                    let labels: Labels = series.labels.into_iter().collect();
                    match self
                        .world
                        .series
                        .iter_mut()
                        .find(|known| known.labels == labels)
                    {
                        Some(known) => known.samples.extend(samples),
                        None => self.world.series.push(Stored {
                            samples: samples.collect(),
                            labels,
                        }),
                    }
                }
                json!({})
            }
            Step::Rows {
                query,
                times,
                series,
            } => {
                let table = self.world.tables.entry(query).or_default();
                for time in times {
                    table.entry(time).or_default();
                }
                for series in series {
                    let labels: Labels = series.labels.into_iter().collect();
                    for (time, value) in &series.samples {
                        let row = Row {
                            labels: labels.clone(),
                            value: number(value),
                        };
                        table.entry(*time).or_default().push(row);
                    }
                }
                json!({})
            }
            Step::Fail { on } => {
                self.world.fails = on;
                json!({})
            }
            Step::Remove { labels } => {
                self.world.removed.push(labels);
                json!({})
            }
            Step::New => {
                *self = Self::default();
                json!({})
            }
            Step::Restart { at } => {
                let saved = self.engine.as_ref().map(taken_apart).unwrap_or_default();
                let text = serde_json::to_string(&saved).expect("a state is JSON");
                let answer = self.load(serde_json::from_str(&text).expect("a saved state"));
                if let (Some(engine), Some(at)) = (&mut self.engine, at) {
                    engine.after_outage(at);
                }
                answer
            }
            Step::Run { at } => {
                // Files with a problem are not loaded, so there can be no rules yet.
                let Some(engine) = &mut self.engine else {
                    return json!({ "messages": [], "alerts": [], "errors": [] });
                };
                let messages = engine.run(at, &self.world);
                let messages: Vec<_> = messages.iter().map(message).collect();
                let (mut alerts, mut errors) = (Vec::new(), Vec::new());
                for (rule, all, error) in engine.alerts() {
                    alerts.extend(all.values().map(|one| alert(rule, one)));
                    errors.extend(error.map(|error| json!({ "alert": rule.name, "error": error })));
                }
                json!({ "messages": messages, "alerts": alerts, "errors": errors })
            }
            Step::Check { text } => match file::parse(&text, EngineOptions::default()) {
                Ok(file) => json!({
                    "rules": file.groups.iter().map(|group| group.rules.len()).sum::<usize>(),
                    "recordings": file.groups.iter().map(|group| group.recordings).sum::<usize>(),
                }),
                Err(problems) => {
                    json!({ "problems": problems.iter().map(ToString::to_string).collect::<Vec<_>>() })
                }
            },
            Step::Queries { text } => match file::parse(&text, EngineOptions::default()) {
                Ok(file) => {
                    let queries = |rule: &Rule| {
                        let limits = rule.settings.limits.iter().flatten();
                        let guards = rule
                            .when
                            .iter()
                            .chain(limits.filter_map(|limit| limit.when.as_ref()));
                        let all = std::iter::once(&rule.query).chain(guards);
                        all.map(|query| query.text.clone()).collect::<Vec<_>>()
                    };
                    let rules = file.groups.iter().flat_map(|group| &group.rules);
                    json!({ "queries": rules.map(queries).collect::<Vec<_>>() })
                }
                Err(problems) => {
                    json!({ "error": problems.iter().map(ToString::to_string).collect::<Vec<_>>() })
                }
            },
            Step::Expand {
                text,
                labels,
                value,
            } => {
                let labels: Labels = labels.into_iter().collect();
                let context = Context {
                    labels: &labels,
                    value: number(&value),
                };
                match Template::parse(&text) {
                    Err(error) => json!({ "refused": error }),
                    Ok(template) => match template.expand(&context) {
                        Ok(text) => json!({ "text": text }),
                        Err(error) => json!({ "error": error }),
                    },
                }
            }
        }
    }
}

/// The state as the Agent stores it: the rules, and each alert on its own.
fn taken_apart(engine: &Engine) -> Saved {
    let mut saved = engine.save_rules();
    let alerts = engine.keyed_alerts(&saved);
    let alerts: Vec<_> = alerts
        .into_iter()
        .map(|(key, alert)| (key, alert.clone()))
        .collect();
    saved.add_alerts(alerts);
    saved
}

fn map(labels: &Labels) -> BTreeMap<&str, &str> {
    labels
        .iter()
        .map(|(name, value)| (&**name, &**value))
        .collect()
}

fn level(level: Level) -> &'static str {
    level.name()
}

fn message(message: &Message) -> Value {
    json!({
        "labels": map(&message.labels),
        "annotations": map(&message.annotations),
        "value": message.value.map(|value| value.to_string()),
        "from": level(message.from),
        "to": level(message.to),
        "reason": match message.reason {
            Reason::Value => "value",
            Reason::NoData => "no data",
            Reason::RuleChanged => "rule changed",
            Reason::Removed => "removed",
            Reason::Limit => "limit",
        },
        "notify": message.notify,
        "is_sent": message.is_sent,
    })
}

fn alert(rule: &Rule, alert: &Alert) -> Value {
    json!({
        "labels": map(&alert.labels),
        "annotations": map(&alert.annotations),
        "value": alert.value.map(|value| value.to_string()),
        "unit": rule.unit,
        "level": level(alert.shown()),
        "pending": alert.is_pending(),
        "since": alert.since_ms,
        "raised": alert.raised_ms,
        "calm_since": alert.calm_since_ms,
        "no_data_since": alert.no_data_since_ms,
    })
}

/// The data of a script.
#[derive(Default)]
struct World {
    series: Vec<Stored>,
    tables: HashMap<String, BTreeMap<i64, Vec<Row>>>,
    removed: Vec<BTreeMap<String, String>>,
    fails: bool,
}

struct Stored {
    labels: Labels,
    samples: Vec<(i64, f64)>,
}

impl Data for World {
    fn rows(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        if self.fails {
            return Err("the query failed".into());
        }
        match self.tables.get(&query.text) {
            None if self.tables.is_empty() => query.rows(self, time_ms, &Control::default()),
            None => Err("the script has no answer for this query".into()),
            Some(table) => table
                .get(&time_ms)
                .cloned()
                .ok_or("the script has no answer for this time".into()),
        }
    }

    fn removed(&self, _: &Rule, labels: &Labels, _: i64) -> bool {
        let has = |label: (&String, &String)| labels.iter().any(|own| (&own.0, &own.1) == label);
        self.removed.iter().any(|wanted| wanted.iter().all(has))
    }
}

impl Provider for World {
    type Query<'a> = &'a World;

    fn open<'a>(&'a self, _: TimeBounds, _: &'a Control) -> Result<Self::Query<'a>, StorageError> {
        Ok(self)
    }
}

impl QueryProvider for &World {
    type Selection<'a>
        = Selection<'a>
    where
        Self: 'a;

    fn select(
        &self,
        request: SelectionRequest<'_>,
        _: &Control,
    ) -> Result<Self::Selection<'_>, StorageError> {
        let matches = |series: &&Stored| {
            request.matchers().all(|matcher| {
                let label = series
                    .labels
                    .iter()
                    .find(|label| label.0.as_bytes() == matcher.name());
                matcher.matches(label.map_or(b"", |label| label.1.as_bytes()))
            })
        };
        let found: Vec<_> = self.series.iter().filter(matches).collect();
        Ok(Selection(found.into_iter()))
    }
}

struct Selection<'a>(std::vec::IntoIter<&'a Stored>);

impl<'a> SeriesSelection for Selection<'a> {
    type Series = &'a Stored;

    fn next(&mut self, _: &Control) -> Result<Option<&'a Stored>, StorageError> {
        Ok(self.0.next())
    }
}

impl storage::Series for &Stored {
    type Vector<'a>
        = Cursor<'a>
    where
        Self: 'a;

    fn label_count(&self) -> usize {
        self.labels.len()
    }

    fn label(&self, index: usize) -> LabelRef<'_> {
        let (name, value) = &self.labels[index];
        LabelRef {
            name: name.as_bytes(),
            value: value.as_bytes(),
        }
    }

    fn vector_cursor(&self, bounds: TimeBounds, _: &Control) -> Result<Cursor<'_>, StorageError> {
        let first = self
            .samples
            .partition_point(|sample| sample.0 < bounds.start_ms);
        let end = self
            .samples
            .partition_point(|sample| sample.0 <= bounds.end_ms);
        Ok(Cursor {
            samples: &self.samples[first..end],
            next: 0,
            again: 0,
        })
    }
}

struct Cursor<'a> {
    samples: &'a [(i64, f64)],
    next: usize,
    again: usize,
}

impl Cursor<'_> {
    fn first(&self, time_ms: i64) -> usize {
        self.samples.partition_point(|sample| sample.0 < time_ms)
    }
}

impl VectorCursor for Cursor<'_> {
    fn next(
        &mut self,
        until_ms: i64,
        _: &mut storage::Row,
    ) -> Result<CursorNext<'_>, StorageError> {
        Ok(match self.samples.get(self.next) {
            None => CursorNext::End,
            Some(sample) if sample.0 > until_ms => CursorNext::BeforeNext,
            Some(sample) => {
                self.next += 1;
                CursorNext::Point(SampleRef::float(sample.0, sample.1))
            }
        })
    }

    fn release(&mut self, from_ms: i64, _: &mut storage::Row) -> Result<(), StorageError> {
        self.next = self.next.max(self.first(from_ms));
        Ok(())
    }

    fn window(&mut self, first_ms: i64, _: &mut storage::Row) -> Result<(), StorageError> {
        self.again = self.first(first_ms);
        Ok(())
    }

    fn window_next(
        &mut self,
        until_ms: i64,
        _: &mut storage::Row,
    ) -> Result<CursorNext<'_>, StorageError> {
        Ok(match self.samples[..self.next].get(self.again) {
            Some(sample) if sample.0 <= until_ms => {
                self.again += 1;
                CursorNext::Point(SampleRef::float(sample.0, sample.1))
            }
            _ => CursorNext::End,
        })
    }
}
