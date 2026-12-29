// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v3/alerts`: the alerts of several nodes, one by one and by what they have in common. An assistant gets tables.

use rustc_hash::{FxHashMap, FxHashSet};

use super::{Form, Place, Sink};
use crate::engine::Status;
use crate::json::{Json, PIECE};
use crate::pattern::Pattern;

/// Which statuses are wanted: all, unless one is named.
#[derive(Clone, Copy, Default)]
pub struct Statuses {
    pub uninitialized: bool,
    pub undefined: bool,
    pub clear: bool,
    /// Each that is worse than clear.
    pub raised: bool,
    pub warning: bool,
    pub critical: bool,
}

impl Statuses {
    fn all(&self) -> [bool; 6] {
        [
            self.uninitialized,
            self.undefined,
            self.clear,
            self.raised,
            self.warning,
            self.critical,
        ]
    }

    pub fn accept(&self, status: i32) -> bool {
        self.accept_any(&Self {
            uninitialized: status == Status::Uninitialized as i32,
            undefined: status == Status::Undefined as i32,
            clear: status == Status::Clear as i32,
            raised: status > Status::Clear as i32,
            warning: status == Status::Warning as i32,
            critical: status == Status::Critical as i32,
        })
    }

    /// Whether one of the statuses that there are is wanted.
    pub fn accept_any(&self, there: &Self) -> bool {
        let wanted = self.all();
        !wanted.contains(&true) || wanted.iter().zip(there.all()).any(|(a, b)| *a && b)
    }
}

/// What `/api/v3/alerts` is asked.
pub struct Question {
    /// For the names of the alerts, case counts.
    pub names: Pattern,
    pub statuses: Statuses,
    /// Only the alert with this number, 0 for all.
    pub number: i64,
    pub form: Form,
    /// The answer has the names of the alerts, and what those of a name have in common,
    pub has_names: bool,
    /// each alert as it is described and as it last changed,
    pub has_alerts: bool,
    /// and its value. With only this, what says which alert it is comes with it.
    pub has_values: bool,
    /// Each member of the answer is in a line of its own.
    pub has_lines: bool,
    /// How many rows a table has at most, 0 for all.
    pub most: usize,
}

/// An alert of either kind as it is now.
pub struct Alert<'a> {
    pub number: i64,
    pub name: &'a [u8],
    /// That of the rule, before the labels are put into it.
    pub common_summary: &'a [u8],
    pub summary: &'a [u8],
    pub info: &'a [u8],
    pub units: &'a [u8],
    pub class: &'a [u8],
    pub component: &'a [u8],
    pub kind: &'a [u8],
    pub recipient: &'a [u8],
    pub source: &'a [u8],
    pub definition: [u8; 16],
    pub context: &'a [u8],
    /// The id and the name of its chart.
    pub chart: &'a [u8],
    pub chart_name: &'a [u8],
    pub family: &'a [u8],
    /// The module that collects the chart. Empty if nobody says it.
    pub module: &'a [u8],
    pub status: i32,
    /// Without one, the answer has no member for it, and a table has `null`.
    pub value: Option<f64>,
    pub updated: i64,
    /// The last change of the status: its two ids, its time and the value then.
    pub last_id: u64,
    pub last_uuid: [u8; 16],
    pub changed: i64,
    pub changed_value: Option<f64>,
}

/// The node that the next alerts are of.
#[derive(Default)]
pub struct Node {
    /// Its place in the list of nodes of the answer.
    pub number: usize,
    /// Only a table has it.
    pub name: Vec<u8>,
}

/// Things with names, in the order in which these came first.
struct Named<T> {
    all: Vec<(Vec<u8>, T)>,
    places: FxHashMap<Vec<u8>, usize>,
}

impl<T> Default for Named<T> {
    fn default() -> Self {
        Self {
            all: Vec::new(),
            places: FxHashMap::default(),
        }
    }
}

impl<T: Default> Named<T> {
    fn place(&mut self, name: &[u8]) -> usize {
        if let Some(place) = self.places.get(name) {
            return *place;
        }
        let place = self.all.len();
        self.places.insert(name.into(), place);
        self.all.push((name.into(), T::default()));
        place
    }

    fn get(&mut self, name: &[u8]) -> &mut T {
        let place = self.place(name);
        &mut self.all[place].1
    }
}

/// How many alerts have a status.
#[derive(Default)]
struct Counts {
    clear: usize,
    warning: usize,
    critical: usize,
    /// Neither a status nor a value. One that was not evaluated yet is no error.
    error: usize,
}

impl Counts {
    fn add(&mut self, status: i32, value: Option<f64>) {
        const CLEAR: i32 = Status::Clear as i32;
        const WARNING: i32 = Status::Warning as i32;
        const CRITICAL: i32 = Status::Critical as i32;
        const UNINITIALIZED: i32 = Status::Uninitialized as i32;
        const REMOVED: i32 = Status::Removed as i32;

        match status {
            CLEAR => self.clear += 1,
            WARNING => self.warning += 1,
            CRITICAL => self.critical += 1,
            UNINITIALIZED | REMOVED => {}
            _ if value.is_some_and(f64::is_finite) => {}
            _ => self.error += 1,
        }
    }
}

/// What the alerts with a name have in common.
#[derive(Default)]
struct Common {
    summary: Vec<u8>,
    counts: Counts,
    alerts: usize,
    /// The numbers of the nodes, each once.
    nodes: Vec<usize>,
    definitions: FxHashSet<[u8; 16]>,
    contexts: Named<()>,
    classes: Named<()>,
    components: Named<()>,
    kinds: Named<()>,
    recipients: Named<()>,
}

impl Common {
    fn add(&mut self, alert: &Alert<'_>, node: usize) {
        if self.alerts == 0 {
            self.summary = alert.common_summary.into();
        }
        self.alerts += 1;
        self.counts.add(alert.status, alert.value);
        // those of a node come together
        if self.nodes.last() != Some(&node) {
            self.nodes.push(node);
        }
        self.definitions.insert(alert.definition);
        for (texts, text) in [
            (&mut self.contexts, alert.context),
            (&mut self.classes, alert.class),
            (&mut self.components, alert.component),
            (&mut self.kinds, alert.kind),
            (&mut self.recipients, alert.recipient),
        ] {
            if !text.is_empty() {
                texts.place(text);
            }
        }
    }
}

/// The alerts that have a text in common, such as the class.
#[derive(Default)]
struct Group {
    counts: Counts,
    alerts: usize,
    /// Those that nobody hears of.
    silent: usize,
    /// How many alerts of `health.d` have it, with or without a chart.
    available: usize,
}

/// By what the alerts are grouped.
#[derive(Default)]
struct Groups {
    kinds: Named<Group>,
    components: Named<Group>,
    classes: Named<Group>,
    recipients: Named<Group>,
    modules: Named<Group>,
}

/// The alerts that a question finds.
pub struct List {
    question: Question,
    node: Node,
    names: Named<Common>,
    groups: Groups,
    /// The alerts one by one, written already: to keep all of them would need more memory than their text.
    written: Json<'static>,
    pieces: Vec<Vec<u8>>,
    alerts: usize,
}

/// Where the answer has its members.
const DEPTH: usize = 1;

impl List {
    pub fn new(question: Question) -> Self {
        let place = Place {
            depth: DEPTH + 1,
            has_members: false,
            has_lines: question.has_lines,
        };
        Self {
            question,
            node: Node::default(),
            names: Named::default(),
            groups: Groups::default(),
            written: Json::part(place),
            pieces: Vec::new(),
            alerts: 0,
        }
    }

    pub fn question(&self) -> &Question {
        &self.question
    }

    pub fn begin_node(&mut self, node: Node) {
        self.node = node;
    }

    /// Whether the question is about the alert with this name and number, if it has a status that is wanted.
    pub fn wants(&self, name: &[u8], number: i64) -> bool {
        [0, number].contains(&self.question.number) && self.question.names.accepts(name)
    }

    /// Whether the answer groups the alerts, see `add_available`.
    pub fn has_groups(&self) -> bool {
        self.question.has_names && !self.question.form.is_mcp
    }

    pub fn add(&mut self, alert: &Alert<'_>) {
        let mut name = None;
        if self.question.has_names {
            // it has been like that: a list of names has no place for an alert without one
            if alert.name.is_empty() {
                return;
            }
            let place = self.names.place(alert.name);
            self.names.all[place].1.add(alert, self.node.number);
            if self.has_groups() {
                self.group(alert);
            }
            name = Some(place);
        }

        if self.question.has_alerts || self.question.has_values {
            self.alerts += 1;
            if self.has_room(self.alerts) {
                self.write_alert(alert, name);
            }
        }
    }

    /// Whether a table can have so many rows.
    fn has_room(&self, rows: usize) -> bool {
        let Question { form, most, .. } = &self.question;
        !form.is_mcp || *most == 0 || rows <= *most
    }

    fn group(&mut self, alert: &Alert<'_>) {
        let module = if alert.module.is_empty() {
            &b"[unset]"[..]
        } else {
            alert.module
        };
        for (groups, text) in [
            (&mut self.groups.kinds, alert.kind),
            (&mut self.groups.components, alert.component),
            (&mut self.groups.classes, alert.class),
            (&mut self.groups.recipients, alert.recipient),
            (&mut self.groups.modules, module),
        ] {
            if text.is_empty() {
                continue;
            }
            let group = groups.get(text);
            group.alerts += 1;
            group.counts.add(alert.status, alert.value);
            group.silent += usize::from(alert.recipient == b"silent");
        }
    }

    /// An alert of `health.d`, whether a chart has it or not. They come after all that charts have.
    pub fn add_available(&mut self, kind: &[u8], component: &[u8], class: &[u8], recipient: &[u8]) {
        for (groups, text) in [
            (&mut self.groups.kinds, kind),
            (&mut self.groups.components, component),
            (&mut self.groups.classes, class),
            (&mut self.groups.recipients, recipient),
        ] {
            if !text.is_empty() {
                groups.get(text).available += 1;
            }
        }
    }

    /// `name` is the place of its name, if the answer has names.
    fn write_alert(&mut self, alert: &Alert<'_>, name: Option<usize>) {
        let Question {
            form,
            has_alerts,
            has_values,
            ..
        } = self.question;
        let key = |short: &'static str, long: &'static str| {
            if form.has_long_names { long } else { short }
        };
        let json = &mut self.written;
        if form.is_mcp {
            json.row();
            json.text("", alert.name);
            json.text("", &self.node.name);
        } else {
            json.item(b'{');
            if let Some(name) = name {
                json.unsigned(key("ati", "alerts_array_index_id"), name as u64);
            }
            json.unsigned(key("ni", "nodes_array_index"), self.node.number as u64);
            if has_alerts {
                json.unsigned(key("gi", "global_id"), alert.last_id);
            }
            json.text(key("nm", "alert"), alert.name);
        }
        if has_alerts {
            json.text(key("ctx", "context"), alert.context);
        }
        if !form.is_mcp {
            json.text(key("ch", "instance_id"), alert.chart);
        }
        json.text(key("ch_n", "instance"), alert.chart_name);

        let number = |json: &mut Json<'_>, key, number: Option<f64>| match number {
            Some(number) => json.number(key, number),
            None if form.is_mcp => json.null(key),
            None => {}
        };
        // a missing id is all zeros in a table
        let id = |json: &mut Json<'_>, key, id| {
            if form.is_mcp {
                json.uuid(key, id);
            } else {
                json.uuid_or_null(key, id);
            }
        };
        if has_alerts {
            json.text(key("st", "status"), Status::name_of(alert.status));
            json.text(key("fami", "family"), alert.family);
            json.text("info", alert.info);
            json.text(key("sum", "summary"), alert.summary);
            json.text("units", alert.units);
            id(json, key("tr_i", "last_transition_id"), alert.last_uuid);
            number(
                json,
                key("tr_v", "last_transition_value"),
                alert.changed_value,
            );
            let changed = key("tr_t", "last_transition_timestamp");
            json.time(changed, alert.changed, form.is_rfc3339);
            id(json, key("cfg", "config_hash_id"), alert.definition);
            json.text(key("src", "source"), alert.source);
            json.text(key("to", "recipients"), alert.recipient);
            json.text(key("tp", "type"), alert.kind);
            json.text(key("cm", "component"), alert.component);
            json.text(key("cl", "classification"), alert.class);
        }
        if has_values {
            number(json, key("v", "last_updated_value"), alert.value);
            let updated = key("t", "last_updated_timestamp");
            json.time(updated, alert.updated, form.is_rfc3339);
        }
        json.close(if form.is_mcp { b']' } else { b'}' });
        if json.len() >= PIECE {
            self.pieces.push(json.take());
        }
    }

    /// Writes the members of the answer. `clean` makes a text what a label may have: the lists of the texts of a name have such ones.
    pub fn write<'s>(
        mut self,
        clean: impl Fn(&[u8]) -> Vec<u8>,
        place: Place,
        sink: &'s mut Sink<'s>,
    ) {
        debug_assert_eq!(place.depth, DEPTH);
        debug_assert_eq!(place.has_lines, self.question.has_lines);
        self.pieces.push(self.written.take());
        let mut json = Json::inside(place, sink);
        if self.question.form.is_mcp {
            self.write_tables(&mut json, clean);
        } else {
            self.write_lists(&mut json, clean);
        }
        json.end_members();
    }

    fn write_lists(self, json: &mut Json<'_>, clean: impl Fn(&[u8]) -> Vec<u8>) {
        let has_long_names = self.question.form.has_long_names;
        if self.question.has_names {
            json.open("alerts", b'[');
            for (place, (name, common)) in self.names.all.iter().enumerate() {
                json.item(b'{');
                common.write(json, place, name, has_long_names, &clean);
                json.close(b'}');
            }
            json.close(b']');

            for (key, groups) in [
                ("alerts_by_type", &self.groups.kinds),
                ("alerts_by_component", &self.groups.components),
                ("alerts_by_classification", &self.groups.classes),
                ("alerts_by_recipient", &self.groups.recipients),
                ("alerts_by_module", &self.groups.modules),
            ] {
                json.open(key, b'[');
                for (name, group) in &groups.all {
                    json.item(b'{');
                    group.write(json, name, has_long_names);
                    json.close(b'}');
                }
                json.close(b']');
            }
        }
        if self.question.has_alerts || self.question.has_values {
            json.open("alert_instances", b'[');
            json.written_items(self.pieces);
            json.close(b']');
        }
    }

    fn write_tables(self, json: &mut Json<'_>, clean: impl Fn(&[u8]) -> Vec<u8>) {
        const OF_A_NAME: [&str; 14] = [
            "Alert Name",
            "Alert Summary",
            "Metrics Contexts",
            "Alert Classifications",
            "Alert Components",
            "Alert Types",
            "Notification Recipients",
            "# of Critical Instances",
            "# of Warning Instances",
            "# of Clear Instances",
            "# of Error Instances",
            "# of Instances Watched",
            "# of Nodes Watched",
            "# of Alert Configurations",
        ];
        const OF_AN_ALERT: [&str; 14] = [
            "Status",
            "Family",
            "Info",
            "Summary",
            "Units",
            "Last Transition ID",
            "Last Transition Value",
            "Last Transition Timestamp",
            "Configuration Hash",
            "Source",
            "Recipients",
            "Type",
            "Component",
            "Classification",
        ];
        const OF_A_VALUE: [&str; 2] = ["Last Updated Value", "Last Updated Timestamp"];

        let Question {
            has_names,
            has_alerts,
            has_values,
            most,
            ..
        } = self.question;
        // says that rows are missing, and how many
        let hint = |json: &mut Json<'_>, key, total: &str, shown: &str, count: usize| {
            if most != 0 && count > most {
                json.open(key, b'{');
                json.text("status", "truncated");
                json.unsigned(total, count as u64);
                json.unsigned(shown, most as u64);
                json.unsigned("cardinality_limit", most as u64);
                json.close(b'}');
            }
        };
        if has_names {
            json.texts("all_alerts_header", OF_A_NAME.into_iter());
            json.open("all_alerts", b'[');
            let most = if most == 0 { usize::MAX } else { most };
            for (name, common) in self.names.all.iter().take(most) {
                json.row();
                common.write_row(json, name, &clean);
                json.close(b']');
            }
            json.close(b']');
            let count = self.names.all.len();
            hint(
                json,
                "__all_alerts_info__",
                "total_alerts",
                "shown_alerts",
                count,
            );
        }
        if has_alerts || has_values {
            let of_an_alert = |names: &'static [&str]| names.iter().filter(move |_| has_alerts);
            let of_a_value = OF_A_VALUE.iter().filter(|_| has_values);
            let names = ["Alert Name", "Hostname"]
                .iter()
                .chain(of_an_alert(&["Context"]))
                .chain(&["Instance Name"])
                .chain(of_an_alert(&OF_AN_ALERT))
                .chain(of_a_value);
            json.texts("alert_instances_header", names.copied());
            json.open("alert_instances", b'[');
            json.written_items(self.pieces);
            json.close(b']');
            let key = "__alert_instances_info__";
            hint(json, key, "total_instances", "shown_instances", self.alerts);
        }
    }
}

impl Counts {
    fn write(&self, json: &mut Json<'_>, has_long_names: bool) {
        for (short, long, count) in [
            ("cr", "critical", self.critical),
            ("wr", "warning", self.warning),
            ("cl", "clear", self.clear),
            ("er", "error", self.error),
        ] {
            json.unsigned(if has_long_names { long } else { short }, count as u64);
        }
    }
}

impl Common {
    fn write(
        &self,
        json: &mut Json<'_>,
        place: usize,
        name: &[u8],
        has_long_names: bool,
        clean: impl Fn(&[u8]) -> Vec<u8>,
    ) {
        let key = |short, long| if has_long_names { long } else { short };
        json.unsigned(key("ati", "alerts_array_index_id"), place as u64);
        json.unsigneds(key("ni", "nodes_array_index"), &self.nodes);
        json.text(key("nm", "alert"), name);
        json.text(key("sum", "summary"), &self.summary);
        self.counts.write(json, has_long_names);
        for (key, count) in [
            (key("in", "instances_count"), self.alerts),
            (key("nd", "nodes_count"), self.nodes.len()),
            (key("cfg", "configurations_count"), self.definitions.len()),
        ] {
            json.unsigned(key, count as u64);
        }
        for (key, texts) in [
            (key("ctx", "contexts"), &self.contexts),
            (key("cls", "classifications"), &self.classes),
            (key("cp", "components"), &self.components),
            (key("ty", "types"), &self.kinds),
            (key("to", "recipients"), &self.recipients),
        ] {
            json.texts(key, cleaned(texts, &clean).iter());
        }
    }

    fn write_row(&self, json: &mut Json<'_>, name: &[u8], clean: impl Fn(&[u8]) -> Vec<u8>) {
        json.text("", name);
        json.text("", &self.summary);
        for texts in [
            &self.contexts,
            &self.classes,
            &self.components,
            &self.kinds,
            &self.recipients,
        ] {
            match &cleaned(texts, &clean)[..] {
                [] => json.null(""),
                [text] => json.text("", text),
                texts => {
                    json.row();
                    for text in texts {
                        json.text("", text);
                    }
                    json.close(b']');
                }
            }
        }
        self.counts.write(json, false);
        for count in [self.alerts, self.nodes.len(), self.definitions.len()] {
            json.unsigned("", count as u64);
        }
    }
}

/// Each text once. Different ones can be the same as a label.
fn cleaned(texts: &Named<()>, clean: impl Fn(&[u8]) -> Vec<u8>) -> Vec<Vec<u8>> {
    let mut all = Named::<()>::default();
    for (text, ()) in &texts.all {
        let text = clean(text);
        if !text.is_empty() {
            all.place(&text);
        }
    }
    all.all.into_iter().map(|(text, ())| text).collect()
}

impl Group {
    fn write(&self, json: &mut Json<'_>, name: &[u8], has_long_names: bool) {
        json.text("name", name);
        self.counts.write(json, has_long_names);
        json.unsigned("running", self.alerts as u64);
        json.unsigned("running_silent", self.silent as u64);
        if self.available > 0 {
            json.unsigned("available", self.available as u64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(form: Form) -> Question {
        Question {
            names: Pattern::default(),
            statuses: Statuses::default(),
            number: 0,
            form,
            has_names: true,
            has_alerts: true,
            has_values: true,
            has_lines: false,
            most: 2,
        }
    }

    fn alert(name: &'static [u8], class: &'static [u8], value: Option<f64>) -> Alert<'static> {
        Alert {
            number: 7,
            name,
            common_summary: b"all",
            summary: b"one",
            info: b"",
            units: b"%",
            class,
            component: b"",
            kind: b"",
            recipient: b"silent",
            source: b"",
            definition: [1; 16],
            context: b"a.b",
            chart: b"a.id",
            chart_name: b"a.name",
            family: b"",
            module: b"",
            status: Status::Undefined as i32,
            value,
            updated: 1,
            last_id: 2,
            last_uuid: [0; 16],
            changed: 0,
            changed_value: value,
        }
    }

    fn written(question: Question, alerts: &[(usize, Alert<'_>)]) -> serde_json::Value {
        let place = Place {
            depth: DEPTH,
            has_members: false,
            has_lines: question.has_lines,
        };
        let mut list = List::new(question);
        for (number, alert) in alerts {
            list.begin_node(Node {
                number: *number,
                name: b"node".into(),
            });
            list.add(alert);
        }
        let mut text = b"{".to_vec();
        let mut sink = |piece: &[u8]| text.extend_from_slice(piece);
        // as C cleans a label, more or less
        let clean = |text: &[u8]| {
            let text = text.to_ascii_lowercase();
            if text == b"_" { Vec::new() } else { text }
        };
        list.write(clean, place, &mut sink);
        text.push(b'}');
        serde_json::from_slice(&text).unwrap_or_else(|error| {
            panic!("{error}: {}", String::from_utf8_lossy(&text));
        })
    }

    #[test]
    fn names_and_nodes() {
        let alerts = [
            (0, alert(b"a", b"A", None)),
            (0, alert(b"a", b"a", Some(1.0))),
            (0, alert(b"", b"none", None)),
            (2, alert(b"b", b"_", None)),
            (2, alert(b"a", b"a", None)),
        ];
        let answer = written(question(Form::default()), &alerts);
        let names = answer["alerts"].as_array().expect("a list");
        assert_eq!(names.len(), 2);
        assert_eq!(names[0]["ni"], serde_json::json!([0, 2]));
        assert_eq!(names[0]["cls"], serde_json::json!(["a"]));
        assert_eq!(names[1]["cls"], serde_json::json!([]));
        assert_eq!((&names[0]["er"], &names[0]["in"]), (&2.into(), &3.into()));
        assert_eq!((&names[0]["nd"], &names[0]["cfg"]), (&2.into(), &1.into()));
        // the texts of the rules are not cleaned here
        let classes = answer["alerts_by_classification"].as_array();
        let classes = classes.expect("a list").iter().map(|class| &class["name"]);
        assert_eq!(classes.collect::<Vec<_>>(), ["A", "a", "_"]);
        assert_eq!(answer["alerts_by_module"][0]["running_silent"], 4);

        let instances = answer["alert_instances"].as_array().expect("a list");
        let of = instances.iter().map(|one| [&one["ati"], &one["ni"]]);
        let of: Vec<_> = of.map(|both| both.map(serde_json::Value::as_u64)).collect();
        assert_eq!(
            of,
            [[0, 0], [0, 0], [1, 2], [0, 2]].map(|both| both.map(Some))
        );
        assert!(instances[0].get("v").is_none() && instances[1]["v"] == 1);
        assert_eq!(instances[0]["tr_i"], serde_json::Value::Null);
        assert!(instances[0]["cfg"].is_string());
    }

    #[test]
    fn tables() {
        let form = Form {
            is_mcp: true,
            ..Form::default()
        };
        let all = [b"a", b"b", b"c"].map(|name: &'static [u8; 1]| (0, alert(name, b"", None)));
        let answer = written(question(form), &all[..2]);
        assert!(answer.get("__all_alerts_info__").is_none());
        assert!(answer.get("__alert_instances_info__").is_none());
        let first = answer["alert_instances"][0].as_array().expect("a row");
        assert!(first.contains(&"00000000-0000-0000-0000-000000000000".into()));

        for has_lines in [false, true] {
            let question = Question {
                has_lines,
                ..question(form)
            };
            let answer = written(question, &all);
            for (header, rows) in [
                ("all_alerts_header", "all_alerts"),
                ("alert_instances_header", "alert_instances"),
            ] {
                let columns = answer[header].as_array().map(Vec::len);
                let rows = answer[rows].as_array().expect("a list");
                assert_eq!(rows.len(), 2);
                assert!(
                    rows.iter()
                        .all(|row| row.as_array().map(Vec::len) == columns)
                );
            }
            assert_eq!(answer["__all_alerts_info__"]["total_alerts"], 3);
            assert_eq!(answer["__alert_instances_info__"]["total_instances"], 3);
        }
    }

    #[test]
    fn statuses() {
        let raised = Statuses {
            raised: true,
            ..Statuses::default()
        };
        let clear = Statuses {
            clear: true,
            ..Statuses::default()
        };
        for status in -2..=4 {
            assert!(Statuses::default().accept(status));
            assert_eq!(raised.accept(status), status > 1, "{status}");
            assert_eq!(clear.accept(status), status == 1, "{status}");
        }
    }
}
