// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v3/alert_transitions`: the changes of the statuses of alerts, a page of them, and what a user can filter them by.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use rustc_hash::FxHashMap;

use super::definition::Definition;
use super::{Form, Place, Sink};
use crate::cloud::read_id;
use crate::definition::uuid;
use crate::engine::Status;
use crate::json::Json;
use crate::pattern::Pattern;

/// A change of the status of an alert.
pub struct Transition<'a> {
    /// The newer, the greater.
    pub id: u64,
    pub uuid: [u8; 16],
    pub node: [u8; 16],
    /// The id of the rule as it was then. Zeros if it is not known.
    pub definition: [u8; 16],
    /// The number of the alert.
    pub alert: i64,
    pub name: Cow<'a, [u8]>,
    /// The id and the name of the chart. `None` is NULL in the database.
    pub chart: Cow<'a, [u8]>,
    pub chart_name: Option<Cow<'a, [u8]>>,
    pub context: Cow<'a, [u8]>,
    pub class: Cow<'a, [u8]>,
    pub component: Cow<'a, [u8]>,
    pub kind: Cow<'a, [u8]>,
    pub units: Cow<'a, [u8]>,
    pub summary: Cow<'a, [u8]>,
    pub info: Cow<'a, [u8]>,
    /// Empty for those of the Agent.
    pub exec: Cow<'a, [u8]>,
    pub recipient: Cow<'a, [u8]>,
    pub when: i64,
    /// How long the alert had the old status, and how long it has been raised, or was.
    pub duration: i64,
    pub raised_for: i64,
    pub status: i32,
    pub old_status: i32,
    /// Without one, the answer has no member for it.
    pub value: Option<f64>,
    pub old_value: Option<f64>,
    /// Those of `log::flags`.
    pub flags: u32,
    pub sent_at: i64,
    pub exit_code: i32,
    pub delay: i32,
    pub delay_until: i64,
}

impl Transition<'_> {
    /// A copy for the page.
    fn keep(&self) -> Transition<'static> {
        let copy = |text: &[u8]| Cow::Owned(text.to_vec());
        Transition {
            name: copy(&self.name),
            chart: copy(&self.chart),
            chart_name: self.chart_name.as_deref().map(copy),
            context: copy(&self.context),
            class: copy(&self.class),
            component: copy(&self.component),
            kind: copy(&self.kind),
            units: copy(&self.units),
            summary: copy(&self.summary),
            info: copy(&self.info),
            exec: copy(&self.exec),
            recipient: copy(&self.recipient),
            ..*self
        }
    }
}

/// Something that a user can filter the transitions by.
pub struct Filter<'a> {
    pub id: &'a [u8],
    pub name: &'a [u8],
    /// Its place on the page of the dashboard.
    pub order: u32,
    /// The values that are wanted. All if it is empty.
    pub pattern: &'a [u8],
}

/// The filters, in the order of the answer.
pub struct Filters<'a> {
    pub status: Filter<'a>,
    pub class: Filter<'a>,
    pub kind: Filter<'a>,
    pub component: Filter<'a>,
    pub recipient: Filter<'a>,
    pub node: Filter<'a>,
    pub alert: Filter<'a>,
    pub chart: Filter<'a>,
    pub context: Filter<'a>,
}

const FILTERS: usize = 9;
/// Which of them is that of the nodes.
const NODE: usize = 5;

/// A filter, with all values that the transitions have.
struct Facet<'a> {
    filter: Filter<'a>,
    pattern: Pattern,
    /// What the answer and the pattern have for a value.
    text_of: fn(&[u8]) -> Vec<u8>,
    /// In the order in which they were seen, and where each one is.
    values: Vec<Value>,
    places: FxHashMap<Box<[u8]>, usize>,
}

struct Value {
    text: Vec<u8>,
    is_wanted: bool,
    /// How many transitions have it that the other filters let through.
    count: u32,
}

impl<'a> Facet<'a> {
    fn new(filter: Filter<'a>) -> Self {
        Self {
            pattern: Pattern::of_request_without_case(filter.pattern),
            filter,
            text_of: <[u8]>::to_vec,
            values: Vec::new(),
            places: FxHashMap::default(),
        }
    }

    /// Called for each transition, of which there can be millions.
    fn value(&mut self, value: &[u8]) -> &mut Value {
        let value = if value.is_empty() { b"unknown" } else { value };
        let place = match self.places.get(value) {
            Some(place) => *place,
            None => {
                let text = (self.text_of)(value);
                self.values.push(Value {
                    is_wanted: self.pattern.accepts(&text),
                    text,
                    count: 0,
                });
                let place = self.values.len() - 1;
                self.places.insert(value.into(), place);
                place
            }
        };
        &mut self.values[place]
    }
}

/// The order of the page: the newest first. Several can have the same id, of both kinds and of several nodes, and only their UUIDs
/// tell them apart. No other transition changes the order of two.
type Order = (Reverse<u64>, [u8; 16]);

fn order(transition: &Transition<'_>) -> Order {
    (Reverse(transition.id), transition.uuid)
}

/// Where a page ended, and so where the next one begins. A user gets it as a text, and gives it back.
pub struct Cursor {
    /// The first second that the pages are about. "The last hour" is another one for each page.
    pub after: i64,
    last: Order,
}

impl Cursor {
    pub fn read(text: &[u8]) -> Option<Self> {
        let mut parts = std::str::from_utf8(text).ok()?.splitn(3, '.');
        let mut part = || parts.next();
        let after = part()?.parse().ok()?;
        let id = part()?.parse().ok()?;
        let uuid = read_id(part()?.as_bytes())?;
        let last = (Reverse(id), uuid);
        Some(Self { after, last })
    }

    fn write(&self) -> String {
        let (Reverse(id), last) = self.last;
        format!("{}.{id}.{}", self.after, uuid(last))
    }
}

/// The first transitions in that order, at most so many.
struct Page {
    most: usize,
    kept: Vec<(Order, Transition<'static>)>,
    /// The last one of a full page. Nothing after it is kept.
    last: Option<Order>,
}

impl Page {
    fn has_place_for(&self, order: Order) -> bool {
        self.last.is_none_or(|last| order < last)
    }

    fn add(&mut self, transition: &Transition<'_>) {
        let order = order(transition);
        if !self.has_place_for(order) {
            return;
        }
        self.kept.push((order, transition.keep()));
        // not each time: that would be slow for a long page
        let count = self.kept.len();
        if count == self.most || count == self.most.saturating_mul(2) {
            self.sort();
            self.last = self.kept.last().map(|(order, _)| *order);
        }
    }

    fn sort(&mut self) {
        self.kept.sort_by_key(|(order, _)| *order);
        self.kept.truncate(self.most);
    }
}

/// A node that the Agent knows.
pub struct Node {
    pub name: Vec<u8>,
    /// The id that Cloud has given it. Zeros if there is none.
    pub cloud_id: [u8; 16],
}

/// The answer, while the transitions come. It is fast when they come with the newest first.
pub struct History<'a> {
    facets: [Facet<'a>; FILTERS],
    /// For the alerts that name none.
    script: &'a [u8],
    recipient: &'a [u8],
    /// Transitions with this id and with smaller ones are only counted.
    anchor: u64,
    /// And those up to here, which the pages before this one had.
    cursor: Option<Cursor>,
    page: Page,
    evaluated: u32,
    matched: u32,
    before: u32,
}

impl<'a> History<'a> {
    /// `most`: how many transitions a page has.
    pub fn new(
        filters: Filters<'a>,
        script: &'a [u8],
        recipient: &'a [u8],
        anchor: u64,
        cursor: Option<Cursor>,
        most: u32,
    ) -> Self {
        let Filters {
            status,
            class,
            kind,
            component,
            recipient: role,
            node,
            alert,
            chart,
            context,
        } = filters;
        let filters = [
            status, class, kind, component, role, node, alert, chart, context,
        ];
        let mut facets = filters.map(Facet::new);
        facets[NODE].text_of = guid_of;
        Self {
            facets,
            script,
            recipient,
            anchor,
            cursor,
            page: Page {
                most: most as usize,
                kept: Vec::new(),
                last: None,
            },
            evaluated: 0,
            matched: 0,
            before: 0,
        }
    }

    /// Whether the page can get this one. Of the others, [`add`](Self::add) needs only what the filters are about.
    pub fn has_place_for(&self, id: u64, uuid: [u8; 16]) -> bool {
        self.page.has_place_for((Reverse(id), uuid))
    }

    pub fn add(&mut self, transition: &Transition<'_>) {
        self.evaluated += 1;
        let recipient = or(&transition.recipient, self.recipient);
        let texts: [&[u8]; FILTERS] = [
            Status::name_of(transition.status).as_bytes(),
            &transition.class,
            &transition.kind,
            &transition.component,
            recipient,
            &transition.node,
            &transition.name,
            transition.chart_name.as_deref().unwrap_or_default(),
            &transition.context,
        ];
        let mut texts = texts.into_iter();
        let mut values = self
            .facets
            .each_mut()
            .map(|facet| facet.value(texts.next().unwrap_or_default()));

        // a value is counted if all other filters want the transition, whatever its own one says
        let mut unwanted = values.iter_mut().filter(|value| !value.is_wanted);
        match (unwanted.next(), unwanted.next()) {
            (None, _) => {}
            (Some(only), None) => {
                only.count += 1;
                return;
            }
            _ => return,
        }
        for value in values {
            value.count += 1;
        }

        self.matched += 1;
        let is_given = |cursor: &Cursor| order(transition) <= cursor.last;
        if transition.id <= self.anchor || self.cursor.as_ref().is_some_and(is_given) {
            self.before += 1;
        } else {
            self.page.add(transition);
        }
    }

    /// The transitions of the answer are complete. Gives the ids of their rules, each one once.
    pub fn definitions(&mut self) -> Vec<[u8; 16]> {
        self.page.sort();
        let mut seen = HashSet::new();
        let ids = self.page.kept.iter().map(|(_, one)| one.definition);
        ids.filter(|id| seen.insert(*id)).collect()
    }

    /// Writes the members of the answer. `node_of` says what is known of the node with this GUID, and `after` is the first second that
    /// the transitions are of.
    pub fn write<'s>(
        mut self,
        definitions: &[Definition],
        node_of: impl Fn(&[u8]) -> Option<Node>,
        after: i64,
        form: Form,
        place: Place,
        sink: &'s mut Sink<'s>,
    ) {
        self.page.sort();
        // asked once, so that all of the answer says the same of a node
        let nodes = self.facets[NODE].values.iter().filter_map(|value| {
            let node = node_of(&value.text)?;
            Some((value.text.clone(), node))
        });
        let nodes: HashMap<Vec<u8>, Node> = nodes.collect();

        let mut json = Json::inside(place, sink);
        if !form.is_mcp {
            json.open("facets", b'[');
            for (place, facet) in self.facets.iter().enumerate() {
                facet.write(&mut json, (place == NODE).then_some(&nodes));
            }
            json.close(b']');
        }
        json.open("transitions", b'[');
        for (_, transition) in &self.page.kept {
            json.item(b'{');
            let guid = uuid(transition.node);
            let node = nodes.get(guid.as_bytes());
            self.write_one(&mut json, transition, &guid, node, form);
            json.close(b'}');
        }
        json.close(b']');
        if form.has_definitions {
            json.open("configurations", b'[');
            for definition in definitions {
                json.item(b'{');
                definition.write(&mut json, self.recipient, form);
                json.close(b'}');
            }
            json.close(b']');
        }

        let returned = self.page.kept.len() as u32;
        let older = self.matched - self.before - returned;
        if form.is_mcp
            && older > 0
            && let Some((last, _)) = self.page.kept.last()
        {
            let last = *last;
            json.text("nextCursor", Cursor { after, last }.write());
        }
        json.open("items", b'{');
        json.integer("evaluated", self.evaluated);
        json.integer("matched", self.matched);
        json.integer("returned", returned);
        json.integer("max_to_return", self.page.most as u32);
        json.integer("before", self.before);
        json.integer("after", older);
        json.close(b'}');
        json.end_members();
    }

    fn write_one(
        &self,
        json: &mut Json<'_>,
        transition: &Transition<'_>,
        guid: &str,
        node: Option<&Node>,
        form: Form,
    ) {
        let not_empty = |text| Some(text).filter(|text: &&[u8]| !text.is_empty());
        let chart_name = transition.chart_name.as_ref().unwrap_or(&transition.chart);

        let id = if form.has_long_names {
            "global_id"
        } else {
            "gi"
        };
        json.unsigned(id, transition.id);
        json.text_or_null("alert", not_empty(&transition.name));
        if !form.is_mcp {
            json.uuid_or_null("transition_id", transition.uuid);
            json.text("machine_guid", guid);
            if let Some(node) = node
                && node.cloud_id != [0; 16]
            {
                json.uuid("node_id", node.cloud_id);
            }
        }
        json.uuid_or_null("config_hash_id", transition.definition);
        if let Some(node) = node {
            json.text("hostname", &node.name);
        }
        if form.is_mcp {
            json.text_or_null("instance", not_empty(chart_name));
        } else {
            json.text_or_null("instance", not_empty(&transition.chart));
            json.text_or_null("instance_n", not_empty(chart_name));
        }
        json.text_or_null("context", not_empty(&transition.context));
        json.text_or_null("component", not_empty(&transition.component));
        json.text_or_null("classification", not_empty(&transition.class));
        json.text_or_null("type", not_empty(&transition.kind));
        json.time("when", transition.when, form.is_rfc3339);
        json.text("info", &transition.info);
        json.text("summary", &transition.summary);
        json.text_or_null("units", not_empty(&transition.units));

        json.open("new", b'{');
        json.text("status", Status::name_of(transition.status));
        if let Some(value) = transition.value {
            json.number("value", value);
        }
        json.close(b'}');

        json.open("old", b'{');
        json.text("status", Status::name_of(transition.old_status));
        if let Some(value) = transition.old_value {
            json.number("value", value);
        }
        json.integer("duration", transition.duration);
        json.integer("raised_duration", transition.raised_for);
        json.close(b'}');

        json.open("notification", b'{');
        json.time("when", transition.sent_at, form.is_rfc3339);
        json.integer("delay", transition.delay);
        json.time("delay_up_to_time", transition.delay_until, form.is_rfc3339);
        json.texts("flags", names_of_flags(transition.flags));
        json.text("exec", or(&transition.exec, self.script));
        json.integer("exec_code", transition.exit_code);
        json.text("to", or(&transition.recipient, self.recipient));
        json.close(b'}');
    }
}

fn or<'a>(text: &'a [u8], other: &'a [u8]) -> &'a [u8] {
    if text.is_empty() { other } else { text }
}

fn guid_of(node: &[u8]) -> Vec<u8> {
    node.try_into().map(uuid).unwrap_or_default().into()
}

fn names_of_flags(flags: u32) -> impl Iterator<Item = &'static str> {
    // some of them only old Agents have set
    const NAMES: [(u32, &str); 11] = [
        (0x1, "PROCESSED"),
        (0x2, "UPDATED"),
        (0x4, "EXEC_RUN"),
        (0x8, "EXEC_FAILED"),
        (0x10, "SILENCED"),
        (0x20, "RUN_ONCE"),
        (0x40, "EXEC_IN_PROGRESS"),
        (0x80, "RECURRING"),
        (0x1000_0000, "SAVED"),
        (0x2000_0000, "ACLK_QUEUED"),
        (0x8000_0000, "NO_CLEAR_NOTIFICATION"),
    ];
    let set = NAMES.into_iter().filter(move |(bit, _)| flags & bit != 0);
    set.map(|(_, name)| name)
}

impl Facet<'_> {
    fn write(&self, json: &mut Json<'_>, nodes: Option<&HashMap<Vec<u8>, Node>>) {
        json.item(b'{');
        json.text("id", self.filter.id);
        json.text("name", self.filter.name);
        json.integer("order", self.filter.order);
        json.open("options", b'[');
        for value in &self.values {
            json.item(b'{');
            json.text("id", &value.text);
            let node = nodes.and_then(|nodes| nodes.get(&value.text));
            json.text("name", node.map_or(&*value.text, |node| &*node.name));
            json.integer("count", value.count);
            json.close(b'}');
        }
        json.close(b']');
        json.close(b'}');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filters(status: &'static str, name: &'static str) -> Filters<'static> {
        let filter = |id: &'static str, pattern: &'static str| Filter {
            id: id.as_bytes(),
            name: id.as_bytes(),
            order: 1,
            pattern: pattern.as_bytes(),
        };
        Filters {
            status: filter("status", status),
            class: filter("class", ""),
            kind: filter("type", ""),
            component: filter("component", ""),
            recipient: filter("role", ""),
            node: filter("node", ""),
            alert: filter("alert", name),
            chart: filter("instance", ""),
            context: filter("context", ""),
        }
    }

    fn transition(id: u64, name: &str, status: Status) -> Transition<'_> {
        Transition {
            id,
            uuid: [1; 16],
            node: [2; 16],
            definition: [3; 16],
            alert: 4,
            name: name.as_bytes().into(),
            chart: b"chart".into(),
            chart_name: None,
            context: b"context".into(),
            class: Cow::default(),
            component: Cow::default(),
            kind: Cow::default(),
            units: b"%".into(),
            summary: Cow::default(),
            info: Cow::default(),
            exec: Cow::default(),
            recipient: Cow::default(),
            when: 1_700_000_000,
            duration: 5,
            raised_for: 6,
            status: status as i32,
            old_status: Status::Clear as i32,
            value: Some(1.5),
            old_value: None,
            flags: 0x8000_0009,
            sent_at: 0,
            exit_code: -1,
            delay: 0,
            delay_until: 60,
        }
    }

    fn numbered(id: u64, uuid: u8) -> Transition<'static> {
        Transition {
            uuid: [uuid; 16],
            ..transition(id, "a", Status::Warning)
        }
    }

    fn ids(history: &mut History<'_>) -> Vec<(u64, u8)> {
        history.page.sort();
        let kept = history.page.kept.iter();
        kept.map(|((id, uuid), _)| (id.0, uuid[0])).collect()
    }

    /// Whatever the size of the page is, it begins like the one that has all.
    #[test]
    fn pages() {
        let history = |most: u32, anchor: u64, cursor| {
            let mut history = History::new(filters("", ""), b"", b"", anchor, cursor, most);
            // those of `health.d`, then those of `alerts.d`
            let first = [(9, 1), (8, 5), (8, 3), (6, 3), (5, 1), (3, 1)];
            for (id, uuid) in first.into_iter().chain([(8, 4), (7, 1), (6, 1), (1, 1)]) {
                let (has_place, kept) = (
                    history.has_place_for(id, [uuid; 16]),
                    history.page.kept.len(),
                );
                history.add(&numbered(id, uuid));
                assert!(has_place || history.page.kept.len() == kept);
            }
            history
        };
        let all = ids(&mut history(100, 0, None));
        let expected = [
            (9, 1),
            (8, 3),
            (8, 4),
            (8, 5),
            (7, 1),
            (6, 1),
            (6, 3),
            (5, 1),
            (3, 1),
            (1, 1),
        ];
        assert_eq!(all, expected);
        for most in 1..11 {
            let mut first = history(most, 0, None);
            assert_eq!(ids(&mut first), all[..(most as usize).min(10)], "{most}");
            assert_eq!((first.evaluated, first.matched), (10, 10));

            // the pages after it have the rest
            let mut pages = ids(&mut first);
            while let Some((id, uuid)) = pages.last() {
                let last = (Reverse(*id), [*uuid; 16]);
                let mut next = history(most, 0, Some(Cursor { after: 0, last }));
                assert_eq!((next.matched, next.before as usize), (10, pages.len()));
                let next = ids(&mut next);
                if next.is_empty() {
                    break;
                }
                pages.extend(next);
            }
            assert_eq!(pages, all, "{most}");
        }
        let mut history = history(100, 6, None);
        assert_eq!(ids(&mut history), all[..5]);
        assert_eq!(history.before, 5);
    }

    #[test]
    fn cursors() {
        let text = "-5.1700000000000001.01010101-0101-0101-0101-010101010101";
        let cursor = Cursor::read(text.as_bytes()).expect("it is one");
        assert_eq!(cursor.after, -5);
        assert_eq!(cursor.last, (Reverse(1_700_000_000_000_001), [1; 16]));
        assert_eq!(cursor.write(), text);
        for wrong in [
            "",
            "x",
            "1700000000000001",
            "1.2",
            "1.2.3",
            "1.-2.01010101-0101-0101-0101-010101010101",
        ] {
            assert!(Cursor::read(wrong.as_bytes()).is_none(), "{wrong}");
        }
    }

    /// However many newer ones come after a full page.
    #[test]
    fn a_page_does_not_grow() {
        let mut history = History::new(filters("", ""), b"", b"", 0, None, 2);
        for id in [2, 1].into_iter().chain((3..100).rev()) {
            history.add(&numbered(id, 1));
            assert!(history.page.kept.len() < 4);
        }
        assert_eq!(ids(&mut history), [(99, 1), (98, 1)]);
    }

    #[test]
    fn a_value_counts_what_the_other_filters_want() {
        let mut history = History::new(filters("WARNING", "A|c*"), b"", b"", 0, None, 10);
        for (id, (name, status)) in [
            ("a", Status::Warning),
            ("b", Status::Warning),
            ("cc", Status::Critical),
            ("d", Status::Critical),
            ("a", Status::Critical),
        ]
        .into_iter()
        .enumerate()
        {
            history.add(&transition(id as u64 + 1, name, status));
        }
        let counts = |place: usize| {
            let values = history.facets[place].values.iter();
            let text = |value: &Value| String::from_utf8_lossy(&value.text).into_owned();
            values
                .map(|value| (text(value), value.count))
                .collect::<Vec<_>>()
        };
        let expected = |values: &[(&str, u32)]| {
            values
                .iter()
                .map(|(text, count)| ((*text).to_owned(), *count))
                .collect::<Vec<_>>()
        };
        assert_eq!(counts(0), expected(&[("WARNING", 1), ("CRITICAL", 2)]));
        assert_eq!(
            counts(6),
            expected(&[("a", 1), ("b", 1), ("cc", 0), ("d", 0)])
        );
        assert_eq!(counts(8), expected(&[("context", 1)]));
        assert_eq!(counts(1), expected(&[("unknown", 1)]));
        assert_eq!((history.evaluated, history.matched), (5, 1));
    }

    #[test]
    fn texts() {
        let mut history = History::new(filters("", ""), b"script", b"admin", 0, None, 1);
        let name = "ä".repeat(30);
        history.add(&transition(1 << 60, &name, Status::Warning));
        history.add(&transition(1, "older", Status::Warning));
        let form = Form {
            is_mcp: true,
            is_rfc3339: true,
            has_definitions: true,
            ..Form::default()
        };
        let place = Place {
            depth: 1,
            has_members: true,
            has_lines: false,
        };
        let node = |_: &[u8]| {
            Some(Node {
                name: b"host".into(),
                cloud_id: [0; 16],
            })
        };
        assert_eq!(history.definitions(), [[3; 16]]);
        let mut text = Vec::new();
        history.write(&[], node, 7, form, place, &mut |piece| {
            text.extend_from_slice(piece);
        });
        let mut expected = br#","transitions":[{"gi":1152921504606846976,"alert":""#.to_vec();
        expected.extend_from_slice(name.as_bytes());
        expected.extend_from_slice(
            br#"","config_hash_id":"03030303-0303-0303-0303-030303030303","hostname":"host","instance":"chart","context":"context","#,
        );
        expected.extend_from_slice(
            br#""component":null,"classification":null,"type":null,"when":"2023-11-14T22:13:20Z","info":"","summary":"","units":"%","#,
        );
        expected.extend_from_slice(
            br#""new":{"status":"WARNING","value":1.5},"old":{"status":"CLEAR","duration":5,"raised_duration":6},"#,
        );
        expected.extend_from_slice(
            br#""notification":{"when":null,"delay":0,"delay_up_to_time":60,"flags":["PROCESSED","EXEC_FAILED","NO_CLEAR_NOTIFICATION"],"#,
        );
        expected.extend_from_slice(
            br#""exec":"script","exec_code":-1,"to":"admin"}}],"configurations":[],"#,
        );
        expected.extend_from_slice(
            br#""nextCursor":"7.1152921504606846976.01010101-0101-0101-0101-010101010101","#,
        );
        expected.extend_from_slice(
            br#""items":{"evaluated":2,"matched":2,"returned":1,"max_to_return":1,"before":0,"after":1}"#,
        );
        assert_eq!(
            String::from_utf8_lossy(&text),
            String::from_utf8_lossy(&expected)
        );
    }
}
