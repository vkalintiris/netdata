// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/definition.rs at 5e09cda807.
//! What a rule says about an alert, as it is shown to people. Its UUID is made from the text, so it is the same on each Agent,
//! and another one after each change.
use netdata_alert_rules::{
    duration,
    file::Rule,
    query::Labels,
    settings::{NoData, Settings},
};
use serde::{Deserialize, Serialize};
use twox_hash::XxHash3_128;
use uuid::{Builder, Uuid};

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Definition {
    pub(crate) name: String,
    pub(crate) context: String,
    pub(crate) expr: String,
    pub(crate) unit: String,
    pub(crate) every_ms: i64,
    /// When the two levels are raised and end, in the words of the file.
    pub(crate) levels: [Option<String>; 2],
    pub(crate) notify: String,
    pub(crate) notify_clear: bool,
    /// As in the file, before the values are put into them.
    pub(crate) labels: Labels,
    pub(crate) annotations: Labels,
}

impl Definition {
    /// `default_recipient`: of a rule without `notify`.
    pub(crate) fn new(
        context: &str,
        rule: &Rule,
        settings: &Settings,
        every_ms: i64,
        default_recipient: &str,
    ) -> Self {
        Self {
            name: rule.name.clone(),
            context: context.into(),
            expr: rule.query.text.clone(),
            unit: rule.unit.clone(),
            every_ms,
            levels: levels(rule, settings),
            notify: settings
                .notify
                .as_deref()
                .unwrap_or(default_recipient)
                .into(),
            notify_clear: settings.notify_clear,
            labels: rule.label_texts.clone(),
            annotations: rule.annotation_texts.clone(),
        }
    }

    /// The text to be stored, and its UUID.
    pub(crate) fn text(&self) -> (Uuid, String) {
        let text = serde_json::to_string(self).expect("a definition is JSON");
        let hash = XxHash3_128::oneshot(text.as_bytes());
        let uuid = Builder::from_custom_bytes(hash.to_be_bytes()).into_uuid();
        (uuid, text)
    }
}

pub(crate) fn text_of<'a>(labels: &'a Labels, name: &str) -> &'a str {
    let label = labels.iter().find(|label| label.0 == name);
    label.map_or("", |label| &label.1)
}

/// When each level is raised and ends, in the words of the file.
pub(crate) fn levels(rule: &Rule, settings: &Settings) -> [Option<String>; 2] {
    let time = |name: &str, ms: i64| (ms > 0).then(|| format!("{name}: {}", duration::text(ms)));
    // What counts for both levels.
    let common = [
        rule.when
            .as_ref()
            .map(|when| format!("when: {}", when.text)),
        time("for", settings.hold_ms),
        time("keep_firing_for", settings.keep_firing_ms),
        (settings.no_data == NoData::Clear).then(|| "no_data: clear".into()),
    ];
    let mut levels = [None, None];
    for (index, level) in levels.iter_mut().enumerate() {
        let limit = settings.limits[index].as_ref().map(|limit| {
            let common = common.iter().flatten().cloned();
            let parts = std::iter::once(limit.to_string()).chain(common);
            parts.collect::<Vec<_>>().join(", ")
        });
        let no_data = match settings.no_data {
            NoData::Raise(after) => {
                after[index].map(|ms| format!("no_data: {}", duration::text(ms)))
            }
            _ => None,
        };
        let parts: Vec<_> = limit.into_iter().chain(no_data).collect();
        *level = (!parts.is_empty()).then(|| parts.join(", "));
    }
    if !settings.has_levels() {
        let is_critical = |label: &(String, String)| label.0 == "severity" && label.1 == "critical";
        let index = usize::from(rule.label_texts.iter().any(is_critical));
        let parts = std::iter::once("the query has a result".to_owned());
        let parts: Vec<_> = parts.chain(common.into_iter().flatten()).collect();
        levels[index] = Some(parts.join(", "));
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;
    use netdata_alert_rules::file;

    fn definition(rule: &str) -> Definition {
        let text = format!("groups: [{{name: g, rules: [{{alert: a, expr: m, {rule}}}]}}]");
        let file = file::parse(&text, Default::default()).expect("a correct file");
        let rule = &file.groups[0].rules[0];
        Definition::new("disk.space", rule, &rule.settings, 10_000, "root")
    }

    #[test]
    fn levels_in_the_words_of_the_file() {
        let levels = |rule: &str| definition(rule).levels.map(Option::unwrap_or_default);
        assert_eq!(
            levels(
                "warning: {above: 90, clear: 80}, critical: {above: 98, when: n}, for: 5m, no_data: {critical: 10m}"
            ),
            [
                "above: 90, clear: 80, for: 5m",
                "above: 98, when: n, for: 5m, no_data: 10m"
            ]
        );
        assert_eq!(levels("for: 1m"), ["the query has a result, for: 1m", ""]);
        assert_eq!(
            levels("labels: {severity: critical}"),
            ["", "the query has a result"]
        );
    }

    #[test]
    fn another_text_has_another_uuid() {
        let uuid = |rule: &str| definition(rule).text().0;
        let one = uuid("warning: {above: 90}");
        assert_eq!(one, uuid("warning: {above: 90}, for: 0s"));
        assert_ne!(one, uuid("warning: {above: 91}"));
        assert_eq!(one.get_version_num(), 8);
    }
}
