// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/form.rs at 5e09cda807.
//! The form of the dashboard for one alert. Its JSON has the fields of a rule or of an override, in the words of a rule file. Only
//! a level and `no_data` look different, because a form needs one field for each choice:
//! `{"is": "above", "limit": 90, "clear": 80}` is `{above: 90, clear: 80}` in a file.
use netdata_alert_rules::{
    duration,
    file::{self, File},
    settings::{Comparison, Limit, NoData, Override, RAISED, Settings},
};
use netdata_promql_engine::EngineOptions;
use serde_json::{Map, Value, json};

pub(crate) type Fields = Map<String, Value>;

/// Hidden in the form: what the files said when it was opened. Only what differs from it is a change of the user, because the
/// dashboard sends the values that nobody touched too.
pub(crate) const FILE: &str = "file";
const EXCEPTIONS: &str = "exceptions";

/// The largest form in bytes. Nobody else can change an alert while one is read.
const LARGEST: usize = 256 * 1024;

/// What the user sent for an alert, understood.
pub(crate) struct Edit {
    /// Without the empty fields.
    form: Fields,
    /// The rule, when there is none in a file.
    pub(crate) rule: Option<File>,
    pub(crate) overrides: Vec<Override>,
    /// The same in the words of a file.
    words: Value,
}

impl Edit {
    pub(crate) fn read(name: &str, json: &str, options: EngineOptions) -> Result<Self, String> {
        if json.len() > LARGEST {
            return Err(format!("the form is larger than {} KB", LARGEST / 1024));
        }
        let mut form: Fields =
            serde_json::from_str(json).map_err(|error| format!("the JSON is wrong: {error}"))?;
        // The page puts the name of a new alert in here too.
        form.remove("name");
        let file = form.remove(FILE);
        prune(&mut form);
        let mut fields = form.clone();
        let exceptions = match fields.remove(EXCEPTIONS) {
            None => Vec::new(),
            Some(Value::Array(exceptions)) => exceptions,
            Some(_) => return Err("exceptions: expected a list".into()),
        };
        let is_rule = fields.contains_key("expr");
        if let Some(file) = file
            && !is_rule
        {
            let file = file.as_str().ok_or("file: expected a text")?;
            let mut file: Fields =
                serde_json::from_str(file).map_err(|error| format!("file: {error}"))?;
            prune(&mut file);
            keep_changes(&mut fields, &file)?;
        }
        let mut words = Fields::new();
        let own = named(name, to_words(fields)?);
        let mut overrides = Vec::new();
        if is_rule {
            let mut rule = own;
            // They say nothing in a rule, which has them so without a word.
            let is_said = |field: &str, value: &Value| match field {
                "warning" | "critical" => value != "off",
                "no_data" => value != "keep",
                _ => true,
            };
            rule.retain(|field, value| is_said(field, value));
            words.insert("groups".into(), json!([{"name": name, "rules": [rule]}]));
        } else if own.len() > 1 {
            overrides.push(Value::Object(own));
        }
        for exception in exceptions {
            let Value::Object(exception) = exception else {
                return Err("exceptions: expected a list of objects".into());
            };
            if !exception.contains_key("labels") {
                return Err("an exception needs the labels of the alerts that it is for".into());
            }
            overrides.push(Value::Object(named(name, to_words(exception)?)));
        }
        if !overrides.is_empty() {
            words.insert("overrides".into(), overrides.into());
        }
        let words = Value::Object(words);
        let mut content = parse(&words, options)?;
        Ok(Self {
            form,
            overrides: std::mem::take(&mut content.overrides),
            rule: is_rule.then_some(content),
            words,
        })
    }

    /// The form of a rule that is only here.
    pub(crate) fn form(&self) -> &Fields {
        &self.form
    }

    pub(crate) fn exceptions(&self) -> Value {
        let exceptions = self.form.get(EXCEPTIONS).cloned();
        exceptions.unwrap_or_else(|| json!([]))
    }

    /// To be put into a file.
    pub(crate) fn yaml(&self) -> String {
        if self.words.as_object().is_some_and(Map::is_empty) {
            return "# Nothing differs from the file of the alert.\n".into();
        }
        let mut text = String::new();
        write_yaml(&self.words, 0, &mut text);
        text
    }
}

/// The same reader as for files. Its places are of no use here, so the line that it means comes first instead.
fn parse(words: &Value, options: EngineOptions) -> Result<File, String> {
    let text = serde_json::to_string_pretty(words).expect("a value is JSON");
    file::parse(&text, options).map_err(|problems| {
        let line = |problem: &netdata_alert_rules::Problem| {
            let line = text.lines().nth(problem.position.line.saturating_sub(1));
            let line = line.unwrap_or_default().trim().trim_end_matches(',');
            match line.starts_with('"') {
                true => format!("{line}: {}", problem.message),
                false => problem.message.clone(),
            }
        };
        let lines: Vec<_> = problems.iter().map(line).collect();
        lines.join("\n")
    })
}

fn named(name: &str, mut fields: Fields) -> Fields {
    fields.insert("alert".into(), name.into());
    fields
}

/// The form sends empty fields for what the user did not fill in.
fn prune(fields: &mut Fields) {
    let is_empty = |value: &Value| match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        Value::Array(values) => values.is_empty(),
        _ => false,
    };
    fields.retain(|name, value| {
        // A label without a text means that it is not there.
        if name == "labels" {
            return !is_empty(value);
        }
        match value {
            Value::Object(fields) => prune(fields),
            Value::Array(values) => values
                .iter_mut()
                .filter_map(Value::as_object_mut)
                .for_each(prune),
            _ => {}
        }
        !is_empty(value)
    });
}

/// JavaScript writes 90 for 90.0.
fn is_same(one: Option<&Value>, other: Option<&Value>) -> bool {
    let number = |value: Option<&Value>| value.and_then(Value::as_f64);
    one == other || (number(one).is_some() && number(one) == number(other))
}

fn is_upward(limit: &Fields) -> Option<bool> {
    let is = limit.get("is")?.as_str()?;
    let named = Comparison::NAMES.into_iter().find(|named| named.0 == is);
    named.map(|named| named.1.upward())
}

/// Removes the fields that the file has with the same value.
fn keep_changes(fields: &mut Fields, file: &Fields) -> Result<(), String> {
    for level in RAISED.map(|level| level.name()) {
        let (Some(Value::Object(own)), Some(Value::Object(known))) =
            (fields.get_mut(level), file.get(level))
        else {
            continue;
        };
        if own.get("is").is_some_and(|is| is == "off") {
            continue;
        }
        for (field, instead) in [
            ("clear", "Set it to the limit, and the level ends at once"),
            ("when", "Give one that is always true"),
        ] {
            // A limit in the other direction does not take the old value.
            let is_kept = field != "clear" || is_upward(own) == is_upward(known);
            if known.contains_key(field) && !own.contains_key(field) && is_kept {
                return Err(format!(
                    "{level}: the file has the field {field}, which cannot be empty here. {instead}"
                ));
            }
            // Another comparison has all values itself.
            if own.get("is") == known.get("is") && is_same(own.get(field), known.get(field)) {
                own.remove(field);
            }
        }
        if own.get("is") == known.get("is") && is_same(own.get("limit"), known.get("limit")) {
            own.remove("is");
            own.remove("limit");
        }
    }
    // Else what the user emptied would silently stay as in the file.
    let emptied = file.keys().find(|name| !fields.contains_key(*name));
    if let Some(name) = emptied {
        return Err(format!(
            "{name}: the file has a value, so it cannot be empty here"
        ));
    }
    fields.retain(|name, value| {
        let is_empty = value.as_object().is_some_and(Map::is_empty);
        !is_empty && !is_same(Some(value), file.get(name))
    });
    Ok(())
}

/// From the form of levels and of `no_data` to their words.
fn to_words(mut fields: Fields) -> Result<Fields, String> {
    for level in RAISED.map(|level| level.name()) {
        let Some(Value::Object(limit)) = fields.get_mut(level) else {
            continue;
        };
        let value = limit.remove("limit");
        match limit.remove("is") {
            Some(is) if is == "off" => {
                fields.insert(level.into(), is);
            }
            Some(Value::String(is)) => {
                let missing = || format!("{level}: the limit is missing");
                limit.insert(is, value.ok_or_else(missing)?);
            }
            None if value.is_none() => {}
            _ => {
                return Err(format!(
                    "{level}: say what the value is, for example \"above\", because there is a limit"
                ));
            }
        }
    }
    if let Some(Value::Object(no_data)) = fields.get_mut("no_data")
        && let Some(then) = no_data.remove("then")
        && then != "raise"
    {
        fields.insert("no_data".into(), then);
    }
    Ok(fields)
}

fn number(value: f64) -> Value {
    match value.fract() == 0.0 && value.abs() < 1e15 {
        true => (value as i64).into(),
        false => value.into(),
    }
}

fn limit_fields(limit: Option<&Limit>) -> Value {
    let Some(limit) = limit else {
        return json!({"is": "off"});
    };
    let mut fields = Fields::new();
    fields.insert("is".into(), limit.comparison.name().into());
    fields.insert("limit".into(), number(limit.limit));
    if let Some(clear) = limit.clear {
        fields.insert("clear".into(), number(clear));
    }
    if let Some(when) = &limit.when {
        fields.insert("when".into(), (&*when.text).into());
    }
    fields.into()
}

/// What an override can change, with its values.
pub(crate) fn fields(settings: &Settings) -> Fields {
    let mut fields = Fields::new();
    let mut add = |name: &str, value: Value| fields.insert(name.into(), value);
    add("enabled", settings.enabled.into());
    if settings.has_levels() {
        for (level, limit) in RAISED.iter().zip(&settings.limits) {
            add(level.name(), limit_fields(limit.as_ref()));
        }
        let no_data = match settings.no_data {
            NoData::Keep => json!({"then": "keep"}),
            NoData::Clear => json!({"then": "clear"}),
            NoData::Raise(after) => {
                let mut fields = Fields::new();
                fields.insert("then".into(), "raise".into());
                for (level, after) in RAISED.iter().zip(after) {
                    let after = after.map(|ms| duration::text(ms).into());
                    fields.extend(after.map(|after| (level.name().to_owned(), after)));
                }
                fields.into()
            }
        };
        add("no_data", no_data);
    }
    add("for", duration::text(settings.hold_ms).into());
    add(
        "keep_firing_for",
        duration::text(settings.keep_firing_ms).into(),
    );
    add("notify", settings.notify.clone().unwrap_or_default().into());
    add("notify_clear", settings.notify_clear.into());
    fields
}

fn duration_schema(title: &str, description: &str) -> Value {
    json!({
        "type": "string", "title": title, "description": description,
        "pattern": r"^(0|(\d+y)?(\d+w)?(\d+d)?(\d+h)?(\d+m)?(\d+s)?(\d+ms)?)$",
    })
}

fn level_schema(title: &str) -> Value {
    let comparisons = Comparison::NAMES.map(|named| named.0);
    let choices: Vec<_> = ["off"].into_iter().chain(comparisons).collect();
    json!({
        "type": "object", "title": title,
        "properties": {
            "is": {"type": "string", "title": "The value is", "enum": choices},
            "limit": {"type": "number", "title": "Limit"},
            "clear": {"type": "number", "title": "Clear", "description": "The value at which the level ends. Without it, the level ends when the value is within the limit again."},
            "when": {"type": "string", "title": "Only when", "description": "A PromQL query. The level is raised only while this query has a result that is not 0."},
        },
    })
}

/// The schema of what an override can change.
fn properties(has_levels: bool) -> Fields {
    let mut properties = Fields::new();
    let mut add = |name: &str, schema: Value| properties.insert(name.into(), schema);
    add("enabled", json!({"type": "boolean", "title": "Enabled"}));
    if has_levels {
        add("warning", level_schema("Warning"));
        add("critical", level_schema("Critical"));
        let time = |level| {
            duration_schema(
                level,
                "Raise this level when data is missing for this time.",
            )
        };
        add(
            "no_data",
            json!({
                "type": "object", "title": "Missing data",
                "properties": {
                    "then": {"type": "string", "title": "When data is missing", "enum": ["keep", "clear", "raise"], "description": "`keep`: the level stays. `clear`: the alert ends. `raise`: the alert is raised after the times below."},
                    "warning": time("Warning after"),
                    "critical": time("Critical after"),
                },
            }),
        );
    }
    add(
        "for",
        duration_schema(
            "For",
            "The condition must be true for this time before the alert is raised. Example: `5m`.",
        ),
    );
    add(
        "keep_firing_for",
        duration_schema(
            "Keep firing for",
            "The alert stays raised for this time after the condition ends.",
        ),
    );
    add(
        "notify",
        json!({"type": "string", "title": "Notify", "description": "The roles that get the notifications, with spaces between them. Empty: the default role. `silent`: nobody."}),
    );
    add(
        "notify_clear",
        json!({"type": "boolean", "title": "Notify when the alert ends"}),
    );
    properties
}

fn exceptions_schema(has_levels: bool) -> Value {
    let mut properties = properties(has_levels);
    let labels = json!({
        "type": "object", "title": "Labels", "description": "The exception is for the alerts that have all of these labels. Example: `mount_point` = `/data`.",
        "additionalProperties": {"type": "string"}, "minProperties": 1,
    });
    properties.insert("labels".into(), labels);
    json!({
        "type": "array", "title": "Exceptions", "description": "Other settings for some of the alerts. Fill in only what is different. The first exception that fits is used.",
        "items": {"type": "object", "properties": properties, "required": ["labels"]},
    })
}

fn set_defaults(properties: &mut Fields, values: &Fields) {
    for (name, value) in values {
        let Some(schema) = properties.get_mut(name) else {
            continue;
        };
        match (value, schema.get_mut("properties")) {
            (Value::Object(values), Some(Value::Object(inner))) => set_defaults(inner, values),
            _ => schema["default"] = value.clone(),
        }
    }
}

/// The value of [`FILE`]. A text, because the page takes the parts of an object for settings.
pub(crate) fn file_text(file: &Fields) -> String {
    Value::Object(file.clone()).to_string()
}

/// The form of an alert whose rule is in a file, which has these fields.
pub(crate) fn schema(description: &str, file: &Fields) -> Value {
    let has_levels = file.contains_key("warning");
    let mut properties = properties(has_levels);
    set_defaults(&mut properties, file);
    properties.insert(EXCEPTIONS.into(), exceptions_schema(has_levels));
    // With its value as the default, the page does not count it as a change of the user.
    let text = json!({"type": "string", "default": file_text(file)});
    properties.insert(FILE.into(), text);
    let levels: &[_] = match has_levels {
        true => &[("Levels", &["enabled", "warning", "critical", "no_data"][..])],
        false => &[("Rule", &["enabled"][..])],
    };
    whole(description, properties, levels, &[])
}

/// The form of an alert whose rule is only here.
pub(crate) fn rule_schema() -> Value {
    let mut properties = properties(true);
    let defaults = json!({
        "enabled": true, "warning": {"is": "off"}, "critical": {"is": "off"}, "no_data": {"then": "keep"},
        "for": "0s", "keep_firing_for": "0s", "notify": "", "notify_clear": true,
    });
    set_defaults(&mut properties, defaults.as_object().expect("an object"));
    let texts = json!({"type": "string"});
    let more = json!({
        "expr": {"type": "string", "title": "Query", "description": "A PromQL query. Each of its results is an alert. With a warning or critical level, the level compares the value of the result. Without one, each result is a raised alert, as in Prometheus.", "minLength": 1},
        "unit": {"type": "string", "title": "Unit", "description": "The unit of the value. Example: `%`."},
        "every": duration_schema("Every", "How often the query runs. Empty: each minute."),
        "when": {"type": "string", "title": "Only when", "description": "A PromQL query. The alert is raised only while this query has a result that is not 0."},
        "labels": {"type": "object", "title": "Labels", "description": "Labels to add to the alert, for example `class`, `type`, `component` and `severity`.", "additionalProperties": texts},
        "annotations": {"type": "object", "title": "Texts", "description": "`summary` is the title of the alert, and `description` explains it. The texts can contain `{{ $labels.mount_point }}` and `{{ $value }}`.", "additionalProperties": texts},
    });
    properties.extend(more.as_object().cloned().expect("an object"));
    properties.insert(EXCEPTIONS.into(), exceptions_schema(true));
    let first = [
        ("Query", &["enabled", "expr", "unit", "every", "when"][..]),
        ("Levels", &["warning", "critical", "no_data"][..]),
        ("Texts", &["annotations", "labels"][..]),
    ];
    whole(
        "An alert that is only on this Agent, not in a file.",
        properties,
        &first,
        &["expr"],
    )
}

fn order_of_settings() -> Value {
    let level = json!({"ui:order": ["is", "limit", "clear", "when", "*"]});
    json!({
        "ui:order": ["labels", "enabled", "warning", "critical", "no_data", "for", "keep_firing_for", "notify", "notify_clear", "*"],
        "warning": level, "critical": level, "no_data": {"ui:order": ["then", "warning", "critical", "*"]},
    })
}

fn whole(
    description: &str,
    properties: Fields,
    first: &[(&str, &[&str])],
    required: &[&str],
) -> Value {
    let last = [
        ("Timing", &["for", "keep_firing_for"][..]),
        ("Notifications", &["notify", "notify_clear"][..]),
        ("Exceptions", &[EXCEPTIONS][..]),
    ];
    let tabs = first.iter().chain(&last);
    let tabs: Vec<_> = tabs
        .map(|(title, fields)| json!({"title": title, "fields": fields}))
        .collect();
    // The properties of JSON have no order of their own.
    let mut ui = order_of_settings();
    let fields = first.iter().chain(&last).flat_map(|(_, fields)| *fields);
    ui["ui:order"] = fields.chain(&["*"]).copied().collect();
    ui[EXCEPTIONS] = json!({"items": order_of_settings()});
    ui["uiOptions"] = json!({"fullPage": true});
    ui["ui:flavour"] = "tabs".into();
    ui["ui:options"] = json!({"tabs": tabs});
    ui[FILE] = json!({"ui:widget": "hidden"});
    ui["expr"] = json!({"ui:widget": "textarea"});
    json!({
        "jsonSchema": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object", "description": description, "properties": properties, "required": required,
        },
        "uiSchema": ui,
    })
}

fn is_plain(text: &str) -> bool {
    let is_time = duration::parse(text).is_ok() && text != "0";
    let is_word = text.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '_' | '/'))
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '.' | '-'));
    // The words that are something else than a text for one of the readers of YAML.
    let is_special = ["true", "false", "yes", "no", "on", "off", "null", "y", "n"]
        .iter()
        .any(|word| text.eq_ignore_ascii_case(word));
    (is_time || is_word) && !is_special
}

/// As people write it. A list or a map is on the lines after its name, all else is JSON, which is YAML too.
fn write_yaml(value: &Value, indent: usize, text: &mut String) {
    let line = |text: &mut String, start: &str, value: &Value, deeper: usize| {
        text.push_str(start);
        match value {
            Value::Object(_) | Value::Array(_) => {
                text.push('\n');
                write_yaml(value, deeper, text);
            }
            Value::String(word) if is_plain(word) => *text += &format!(" {word}\n"),
            _ => *text += &format!(" {value}\n"),
        }
    };
    let space = " ".repeat(indent);
    match value {
        Value::Object(fields) => {
            let mut fields: Vec<_> = fields.iter().collect();
            fields.sort_by_key(|(name, _)| {
                let rank = match &***name {
                    "alert" | "name" => 0,
                    "expr" | "labels" => 1,
                    _ => 2,
                };
                // the order in the map depends on a feature of `serde_json` that any crate can turn on
                (rank, *name)
            });
            for (name, value) in fields {
                let name = match is_plain(name) {
                    true => name.clone(),
                    false => Value::from(&**name).to_string(),
                };
                line(text, &format!("{space}{name}:"), value, indent + 2);
            }
        }
        Value::Array(values) => {
            for value in values {
                let mut item = String::new();
                write_yaml(value, indent + 2, &mut item);
                text.push_str(&space);
                text.push('-');
                text.push_str(&item[indent + 1..]);
            }
        }
        _ => unreachable!("a list has only objects"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(rule: &str) -> Settings {
        let text = format!("groups: [{{name: g, rules: [{{alert: a, expr: m, {rule}}}]}}]");
        let file = file::parse(&text, Default::default()).expect("a correct file");
        file.groups[0].rules[0].settings.clone()
    }

    fn read(json: &Value) -> Result<Edit, String> {
        Edit::read("a", &json.to_string(), Default::default())
    }

    const RULE: &str =
        "warning: {above: 90, clear: 80, when: n}, critical: {below: 1.5}, for: 1m, notify: dba";

    /// The form as the dashboard sends it, with these changes.
    fn sent(rule: &str, changes: &[(&str, Value)]) -> Value {
        let fields = Value::Object(fields(&settings(rule)));
        let mut form = fields.clone();
        for (path, value) in changes {
            *form.pointer_mut(path).expect("a field") = value.clone();
        }
        form["exceptions"] = json!([]);
        form[FILE] = fields.to_string().into();
        form
    }

    fn yaml(rule: &str, changes: &[(&str, Value)]) -> String {
        read(&sent(rule, changes)).expect("a correct form").yaml()
    }

    #[test]
    fn only_what_the_user_changed_is_an_override() {
        let rules = [
            RULE,
            "for: 5m, keep_firing_for: 1h",
            "warning: {at_least: 3}, no_data: {critical: 10m}, enabled: false, notify_clear: false",
            "critical: {at_most: -2}, no_data: clear",
        ];
        for rule in rules {
            let edit = read(&sent(rule, &[])).expect("a correct form");
            assert_eq!((edit.overrides.len(), edit.rule.is_some()), (0, false));
        }
        let start = "overrides:\n  - alert: a\n";
        for (changes, expected) in [
            (vec![("/for", json!("5m"))], "    for: 5m\n"),
            (
                vec![("/warning/limit", json!(95))],
                "    warning:\n      above: 95\n",
            ),
            (
                vec![("/warning/clear", json!(85.5))],
                "    warning:\n      clear: 85.5\n",
            ),
            (
                vec![("/warning/is", json!("off"))],
                "    warning: \"off\"\n",
            ),
            (
                vec![("/warning/is", json!("at_least"))],
                "    warning:\n      at_least: 90\n      clear: 80\n      when: \"n\"\n",
            ),
            (
                vec![("/critical/limit", json!(1))],
                "    critical:\n      below: 1\n",
            ),
            (
                vec![("/no_data", json!({"then": "clear"}))],
                "    no_data: clear\n",
            ),
            (
                vec![(
                    "/no_data",
                    json!({"then": "raise", "warning": "", "critical": "10m"}),
                )],
                "    no_data:\n      critical: 10m\n",
            ),
            (
                vec![
                    ("/enabled", json!(false)),
                    ("/notify", json!("sysadmin dba")),
                ],
                "    enabled: false\n    notify: \"sysadmin dba\"\n",
            ),
        ] {
            assert_eq!(yaml(RULE, &changes), format!("{start}{expected}"));
        }
        // JavaScript writes 90 for 90.0, and a program sends only what it wants.
        let text = yaml(RULE, &[("/warning/limit", json!(90.0))]);
        assert!(text.starts_with("# Nothing"), "{text}");
        let edit = read(&json!({"warning": {"above": 90}})).expect("a correct form");
        assert_eq!(edit.overrides.len(), 1);
    }

    #[test]
    fn an_emptied_field_is_refused_with_another_comparison_too() {
        for (is, emptied, is_refused) in [
            ("at_least", "clear", true),
            ("at_least", "when", true),
            ("below", "clear", false),
            ("below", "when", true),
            ("off", "clear", false),
        ] {
            let mut form = sent(RULE, &[("/warning/is", json!(is))]);
            form["warning"][emptied] = Value::Null;
            if is == "below" && emptied == "when" {
                form["warning"]["clear"] = json!(95);
            }
            let result = read(&form).map(|_| ());
            assert_eq!(result.is_err(), is_refused, "{is} {emptied} {result:?}");
        }
    }

    #[test]
    fn exceptions_have_only_what_is_filled_in() {
        let mut form = sent(RULE, &[]);
        form["exceptions"] = json!([{
            "labels": {"mount_point": "/data", "node": ""},
            "warning": {"is": "above", "limit": 97, "clear": null}, "critical": {}, "for": "", "notify_clear": false,
        }]);
        let edit = read(&form).expect("a correct form");
        assert_eq!(
            edit.yaml(),
            "overrides:\n  - alert: a\n    labels:\n      mount_point: /data\n      node: \"\"\n    notify_clear: false\n    warning:\n      above: 97\n"
        );
        assert_eq!(edit.overrides[0].labels.len(), 2);
    }

    #[test]
    fn a_rule_that_is_only_here() {
        let form = json!({
            "enabled": true, "expr": "sum(x)", "unit": "%", "warning": {"is": "above", "limit": 90}, "critical": {"is": "off"},
            "no_data": {"then": "keep"}, "for": "0s", "labels": {"class": "Errors"},
            "annotations": {"summary": "It is {{ $value }}", "description": "one\ntwo"},
            "exceptions": [{"labels": {"a": "1"}, "for": "5m"}],
        });
        let edit = read(&form).expect("a correct form");
        let expected = r#"groups:
  - name: a
    rules:
      - alert: a
        expr: "sum(x)"
        labels:
          class: Errors
        annotations:
          description: "one\ntwo"
          summary: "It is {{ $value }}"
        enabled: true
        for: 0s
        unit: "%"
        warning:
          above: 90
overrides:
  - alert: a
    labels:
      a: "1"
    for: 5m
"#;
        assert_eq!(edit.yaml(), expected);
        let again = file::parse(expected, Default::default()).expect("a correct file");
        assert_eq!((again.groups[0].rules.len(), again.overrides.len()), (1, 1));
        assert!(edit.rule.is_some_and(|file| file.overrides.is_empty()));
        // An ordinary rule.
        let form = json!({"expr": "x > 5", "warning": {"is": "off"}, "critical": {"is": "off"}, "no_data": {"then": "keep"}});
        let rule = read(&form).expect("a correct form").rule.expect("a rule");
        assert!(!rule.groups[0].rules[0].settings.has_levels());
    }

    #[test]
    fn what_is_wrong_names_the_field() {
        let mut removed = sent(RULE, &[]);
        removed["warning"]["clear"] = Value::Null;
        for (form, expected) in [
            (
                json!({"for": "5 minutes"}),
                "\"for\": \"5 minutes\": \"5 minutes\" is not a duration",
            ),
            (json!({"fro": "5m"}), "\"fro\": \"5m\": "),
            (json!({"expr": "sum("}), "\"expr\": \"sum(\": "),
            (
                json!({"warning": {"is": "above"}}),
                "warning: the limit is missing",
            ),
            (
                json!({"exceptions": [{"labels": {"a": "1"}, "critical": {"limit": 40}}]}),
                "critical: say what the value is",
            ),
            (
                json!({"exceptions": [{"for": "5m"}]}),
                "an exception needs the labels",
            ),
            (
                json!({"exceptions": {"for": "5m"}}),
                "exceptions: expected a list",
            ),
            (
                json!({"exceptions": [1]}),
                "exceptions: expected a list of objects",
            ),
            (json!([]), "the JSON is wrong"),
            (removed, "warning: the file has the field clear"),
        ] {
            let error = read(&form).err().unwrap_or_default();
            assert!(error.starts_with(expected), "{form}: {error}");
        }
    }

    #[test]
    fn the_schema_has_the_values_of_the_file_as_defaults() {
        let file = fields(&settings(RULE));
        let schema = schema("From a file.", &file);
        let default =
            |path: &str| schema.pointer(&format!("/jsonSchema/properties/{path}/default"));
        assert_eq!(default("warning/properties/limit"), Some(&json!(90)));
        assert_eq!(default("critical/properties/is"), Some(&json!("below")));
        assert_eq!(default("critical/properties/clear"), None);
        assert_eq!(default("for"), Some(&json!("1m")));
        assert_eq!(default("exceptions/items/properties/for"), None);
        let ordinary = super::schema("", &fields(&settings("for: 1m")));
        assert_eq!(ordinary.pointer("/jsonSchema/properties/warning"), None);
    }
}
