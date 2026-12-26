// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads a rule file. An ordinary file of Prometheus is one; the fields that Prometheus does not have are listed at
//! [`Rule`] and [`Override`].
use crate::{
    Position, Problem, duration,
    query::{Labels, Query},
    settings::{Comparison, LevelChange, Limit, LimitChange, NoData, Override, RAISED, Settings},
    template::Template,
    yaml::{self, Entry, Node, Value},
};
use netdata_promql_engine::EngineOptions;

#[derive(Clone, Debug)]
pub struct File {
    pub groups: Vec<Group>,
    /// Changes of rules in any file, see [`crate::settings::effective`].
    pub overrides: Vec<Override>,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub name: String,
    pub interval_ms: Option<i64>,
    pub query_offset_ms: i64,
    /// The most alerts that a rule may have, 0 for any number.
    pub limit: usize,
    pub rules: Vec<Rule>,
    /// How many recording rules the group has. They are checked and not run.
    pub recordings: usize,
}

/// One alert. What Prometheus does not have: `warning`, `critical`, `when`, `no_data`, `unit`, `notify`, `notify_clear`,
/// `every`, `enabled`.
#[derive(Clone, Debug)]
pub struct Rule {
    pub name: String,
    pub line: usize,
    pub query: Query,
    /// The levels count only while this gives a row for the alert.
    pub when: Option<Query>,
    pub unit: String,
    pub every_ms: Option<i64>,
    pub labels: Vec<(String, Template)>,
    /// The labels as they are in the file. With the name, they tell which rule of a changed file is this one.
    pub label_texts: Labels,
    pub annotations: Vec<(String, Template)>,
    pub annotation_texts: Labels,
    pub settings: Settings,
}

/// All problems of the file, or the file.
pub fn parse(text: &str, options: EngineOptions) -> Result<File, Vec<Problem>> {
    let mut reader = Reader {
        options,
        problems: Vec::new(),
    };
    let file = match yaml::parse(text) {
        Ok(root) => reader.file(root.as_ref()),
        Err(problem) => return Err(vec![problem]),
    };
    if reader.problems.is_empty() {
        return Ok(file);
    }
    reader.problems.sort_by_key(|problem| problem.position);
    Err(reader.problems)
}

fn without_positions(texts: &[(String, String, Position)]) -> Labels {
    let pairs = texts.iter();
    pairs
        .map(|(name, text, _)| (name.clone(), text.clone()))
        .collect()
}

/// The entries of a map, taken one by one, so that what is left is not known.
struct Fields<'a> {
    position: Position,
    left: Vec<&'a Entry>,
}

impl<'a> Fields<'a> {
    /// A field without a value is as good as absent, as in Prometheus.
    fn take(&mut self, name: &str) -> Option<&'a Node> {
        let at = self.left.iter().position(|entry| entry.key == name)?;
        let node = &self.left.remove(at).value;
        (!matches!(node.value, Value::Null)).then_some(node)
    }
}

struct Reader {
    options: EngineOptions,
    problems: Vec<Problem>,
}

impl Reader {
    fn problem(&mut self, position: Position, message: impl Into<String>) {
        let message = message.into();
        self.problems.push(Problem { position, message });
    }

    fn check<T>(&mut self, position: Position, result: Result<T, String>) -> Option<T> {
        result
            .map_err(|message| self.problem(position, message))
            .ok()
    }

    fn fields<'a>(&mut self, node: &'a Node) -> Fields<'a> {
        let left = match &node.value {
            Value::Map(entries) => entries.iter().collect(),
            Value::Null => Vec::new(),
            _ => {
                self.problem(node.position, "expected a map");
                Vec::new()
            }
        };
        Fields {
            position: node.position,
            left,
        }
    }

    fn rest(&mut self, fields: Fields<'_>) {
        for entry in fields.left {
            self.problem(
                entry.position,
                format!("the field \"{}\" is not known here", entry.key),
            );
        }
    }

    fn list<'a>(&mut self, node: Option<&'a Node>) -> &'a [Node] {
        match node.map(|node| (&node.value, node.position)) {
            None => &[],
            Some((Value::List(nodes), _)) => nodes,
            Some((_, position)) => {
                self.problem(position, "expected a list");
                &[]
            }
        }
    }

    fn text(&mut self, node: Option<&Node>) -> Option<String> {
        let node = node?;
        match &node.value {
            Value::Text(text) => Some(text.clone()),
            _ => {
                self.problem(node.position, "expected a text");
                None
            }
        }
    }

    fn read<T>(
        &mut self,
        node: Option<&Node>,
        read: impl FnOnce(&str) -> Result<T, String>,
    ) -> Option<T> {
        let text = self.text(node)?;
        self.check(node?.position, read(&text))
    }

    fn duration(&mut self, node: Option<&Node>) -> Option<i64> {
        self.read(node, duration::parse)
    }

    fn number(&mut self, node: Option<&Node>) -> Option<f64> {
        self.read(node, |text| match text.parse::<f64>() {
            Ok(number) if number.is_finite() => Ok(number),
            _ => Err(format!("\"{text}\" is not a number")),
        })
    }

    fn switch(&mut self, node: Option<&Node>) -> Option<bool> {
        self.read(node, |text| match text {
            "true" | "yes" | "on" => Ok(true),
            "false" | "no" | "off" => Ok(false),
            _ => Err("expected true or false".into()),
        })
    }

    fn guard(&mut self, node: Option<&Node>) -> Option<Query> {
        let options = self.options;
        self.read(node, |text| Query::condition(text, options))
    }

    /// In the order of the names.
    fn texts(&mut self, node: Option<&Node>, what: &str) -> Vec<(String, String, Position)> {
        let Some(node) = node else {
            return Vec::new();
        };
        let mut texts = Vec::new();
        for entry in self.fields(node).left {
            if entry.key.is_empty() || (what == "label" && entry.key == "__name__") {
                self.problem(
                    entry.position,
                    format!("\"{}\" cannot be the name of a {what}", entry.key),
                );
            }
            let text = match entry.value.value {
                Value::Null => Some(String::new()),
                _ => self.text(Some(&entry.value)),
            };
            texts.extend(text.map(|text| (entry.key.clone(), text, entry.value.position)));
        }
        texts.sort();
        texts
    }

    fn templates(&mut self, texts: Vec<(String, String, Position)>) -> Vec<(String, Template)> {
        let mut templates = Vec::new();
        for (name, text, position) in texts {
            let template = Template::parse(&text).map_err(|error| format!("{name}: {error}"));
            templates.extend(
                self.check(position, template)
                    .map(|template| (name, template)),
            );
        }
        templates
    }

    fn file(&mut self, root: Option<&Node>) -> File {
        let mut file = File {
            groups: Vec::new(),
            overrides: Vec::new(),
        };
        let Some(root) = root else {
            return file;
        };
        let mut fields = self.fields(root);
        for node in self.list(fields.take("groups")) {
            let group = self.group(node);
            if file.groups.iter().any(|known| known.name == group.name) {
                self.problem(
                    node.position,
                    format!("there is another group \"{}\" in this file", group.name),
                );
            }
            file.groups.push(group);
        }
        for node in self.list(fields.take("overrides")) {
            let Some(change) = self.change(node) else {
                continue;
            };
            if file.overrides.iter().any(|before| before.hides(&change)) {
                self.problem(
                    node.position,
                    "this override is never used: one before it is for the same alerts",
                );
            }
            file.overrides.push(change);
        }
        self.rest(fields);
        file
    }

    fn group(&mut self, node: &Node) -> Group {
        let mut fields = self.fields(node);
        let name = self.text(fields.take("name")).unwrap_or_default();
        if name.is_empty() {
            self.problem(fields.position, "the group needs a name");
        }
        let shared = self.texts(fields.take("labels"), "label");
        let mut group = Group {
            name,
            interval_ms: self
                .duration(fields.take("interval"))
                .filter(|interval| *interval > 0),
            query_offset_ms: self.duration(fields.take("query_offset")).unwrap_or(0),
            limit: 0,
            rules: Vec::new(),
            recordings: 0,
        };
        // Prometheus takes a negative limit as none.
        let limit = self.read(fields.take("limit"), |text| match text.parse::<i64>() {
            Ok(limit) => Ok(limit.max(0) as usize),
            Err(_) => Err(format!("\"{text}\" is not a whole number")),
        });
        group.limit = limit.unwrap_or(0);
        for node in self.list(fields.take("rules")) {
            let mut fields = self.fields(node);
            let record = self.text(fields.take("record"));
            let alert = self.text(fields.take("alert"));
            match (
                record.filter(|name| !name.is_empty()),
                alert.filter(|name| !name.is_empty()),
            ) {
                (Some(_), Some(_)) => {
                    self.problem(node.position, "a rule has either alert or record, not both")
                }
                (None, None) => {
                    self.problem(node.position, "the rule needs a name: alert or record")
                }
                (Some(name), None) => {
                    self.recording(name, fields);
                    group.recordings += 1;
                }
                (None, Some(name)) => {
                    // The Agent, its log and the scripts cannot show it.
                    if name.contains(char::is_control) {
                        self.problem(node.position, "the name has a control character");
                    }
                    group.rules.extend(self.rule(name, fields, &shared));
                }
            }
        }
        self.rest(fields);
        group
    }

    fn expression(&mut self, fields: &mut Fields<'_>) -> Option<Query> {
        match fields.take("expr") {
            Some(node) if !matches!(&node.value, Value::Text(text) if text.is_empty()) => {
                let options = self.options;
                self.read(Some(node), |text| Query::new(text, options))
            }
            _ => {
                self.problem(fields.position, "the rule needs an expr");
                None
            }
        }
    }

    fn recording(&mut self, name: String, mut fields: Fields<'_>) {
        self.expression(&mut fields);
        if name.contains(['{', '}']) {
            self.problem(
                fields.position,
                format!("\"{name}\" cannot be the name of a metric; does it belong into expr?"),
            );
        }
        self.texts(fields.take("labels"), "label");
        if let Some(node) = fields.take("metadata") {
            let mut metadata = self.fields(node);
            for name in ["help", "unit"] {
                self.text(metadata.take(name));
            }
            let types = [
                "",
                "counter",
                "gauge",
                "histogram",
                "gaugehistogram",
                "summary",
                "info",
                "stateset",
                "unknown",
            ];
            self.read(metadata.take("type"), |text| match types.contains(&text) {
                true => Ok(()),
                false => Err(format!("\"{text}\" is not the type of a metric")),
            });
            self.rest(metadata);
        }
        self.rest(fields);
    }

    fn rule(
        &mut self,
        name: String,
        mut fields: Fields<'_>,
        shared: &[(String, String, Position)],
    ) -> Option<Rule> {
        let line = fields.position.line;
        let expr = fields.left.iter().find(|entry| entry.key == "expr");
        let expr_at = expr.map_or(fields.position, |entry| entry.value.position);
        let query = self.expression(&mut fields);
        let mut labels = self.texts(fields.take("labels"), "label");
        for label in shared {
            if labels.iter().all(|own| own.0 != label.0) {
                labels.push(label.clone());
            }
        }
        // As in Prometheus, a label without a text says nothing, except that the one of the group is not wanted.
        labels.retain(|label| !label.1.is_empty());
        labels.sort();
        let places: Vec<_> = labels.iter().map(|label| label.2).collect();
        let label_texts = without_positions(&labels);
        let labels = self.templates(labels);
        let annotations = self.texts(fields.take("annotations"), "annotation");
        let annotation_texts = without_positions(&annotations);
        let annotations = self.templates(annotations);

        let limits = RAISED.map(|level| {
            let node = fields.take(level.name())?;
            let change = self.limit(node);
            let Some((comparison, limit)) = change.comparison else {
                self.problem(
                    node.position,
                    "the level needs one of above, below, at_least and at_most",
                );
                return None;
            };
            let limit = Limit {
                comparison,
                limit,
                clear: change.clear,
                when: change.when,
            };
            self.check(node.position, limit.check());
            Some(limit)
        });
        let limited = limits.iter().any(Option::is_some);
        let no_data_at = fields
            .left
            .iter()
            .find(|entry| entry.key == "no_data")
            .map(|entry| entry.position);
        let no_data = self.no_data(fields.take("no_data"));
        let no_data_at = no_data_at.filter(|_| no_data.is_some());
        let no_data = no_data.unwrap_or_default();
        let levels = limited || matches!(no_data, NoData::Raise(_));
        if !levels && let Some(position) = no_data_at {
            let message = "without warning and critical, no_data needs a level with a time such as {critical: 10m}";
            self.problem(position, message);
        }
        if !limited && let Some(entry) = fields.left.iter().find(|entry| entry.key == "when") {
            self.problem(
                entry.position,
                "when is only for a rule with warning or critical",
            );
        }
        for ((name, template), position) in labels.iter().zip(places) {
            if levels && template.uses_value() {
                let message = format!(
                    "the label {name} changes with the value, so each value would be another alert"
                );
                self.problem(position, message);
            }
        }
        let every_ms = fields.take("every");
        let every_ms = self.positive(every_ms);
        let rule = Rule {
            name,
            line,
            when: self.guard(fields.take("when")),
            unit: self.text(fields.take("unit")).unwrap_or_default(),
            every_ms,
            labels,
            label_texts,
            annotations,
            annotation_texts,
            settings: Settings {
                enabled: self.switch(fields.take("enabled")).unwrap_or(true),
                limits,
                no_data,
                hold_ms: self.duration(fields.take("for")).unwrap_or(0),
                keep_firing_ms: self.duration(fields.take("keep_firing_for")).unwrap_or(0),
                notify: self.text(fields.take("notify")),
                notify_clear: self.switch(fields.take("notify_clear")).unwrap_or(true),
            },
            query: match query {
                Some(query) => query,
                None => {
                    self.rest(fields);
                    return None;
                }
            },
        };
        self.check(expr_at, rule.settings.check(&rule.query));
        self.rest(fields);
        Some(rule)
    }

    fn positive(&mut self, node: Option<&Node>) -> Option<i64> {
        self.read(node, |text| match duration::parse(text)? {
            0 => Err("this must be more than 0".into()),
            time => Ok(time),
        })
    }

    /// A level of a rule, or the changed fields of one in an override.
    fn limit(&mut self, node: &Node) -> LimitChange {
        let mut fields = self.fields(node);
        let mut change = LimitChange::default();
        for (name, comparison) in Comparison::NAMES {
            let Some(limit) = fields.take(name) else {
                continue;
            };
            if change.comparison.is_some() {
                self.problem(
                    limit.position,
                    "a level has only one of above, below, at_least and at_most",
                );
            }
            change.comparison = self
                .number(Some(limit))
                .map(|limit| (comparison, limit))
                .or(change.comparison);
        }
        change.clear = self.number(fields.take("clear"));
        change.when = self.guard(fields.take("when"));
        self.rest(fields);
        change
    }

    fn no_data(&mut self, node: Option<&Node>) -> Option<NoData> {
        let node = node?;
        if let Value::Text(text) = &node.value {
            return match &**text {
                "keep" => Some(NoData::Keep),
                "clear" => Some(NoData::Clear),
                _ => {
                    self.problem(
                        node.position,
                        "expected keep, clear, or a level with a time such as {critical: 10m}",
                    );
                    None
                }
            };
        }
        let mut fields = self.fields(node);
        let times = RAISED.map(|level| self.duration(fields.take(level.name())));
        self.rest(fields);
        if times == [None; 2] {
            self.problem(
                node.position,
                "no_data needs a level with a time such as {critical: 10m}",
            );
            return None;
        }
        Some(NoData::Raise(times))
    }

    fn change(&mut self, node: &Node) -> Option<Override> {
        let mut fields = self.fields(node);
        let alert = self.text(fields.take("alert"));
        if alert.is_none() {
            self.problem(node.position, "the override needs the name of an alert");
        }
        let labels = self.texts(fields.take("labels"), "label");
        let change = Override {
            alert: alert.unwrap_or_default(),
            labels: labels
                .into_iter()
                .map(|(name, value, _)| (name, value))
                .collect::<Labels>(),
            enabled: self.switch(fields.take("enabled")),
            levels: RAISED.map(|level| {
                let node = fields.take(level.name())?;
                match &node.value {
                    Value::Text(text) if text == "off" => Some(LevelChange::Off),
                    _ => Some(LevelChange::Change(self.limit(node))),
                }
            }),
            no_data: self.no_data(fields.take("no_data")),
            hold_ms: self.duration(fields.take("for")),
            keep_firing_ms: self.duration(fields.take("keep_firing_for")),
            notify: self.text(fields.take("notify")),
            notify_clear: self.switch(fields.take("notify_clear")),
        };
        self.rest(fields);
        Some(change)
    }
}
