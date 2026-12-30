// SPDX-License-Identifier: GPL-3.0-or-later
//! The typed form of `/api/v1/data`, `/api/v2/data` and `/api/v3/data`.

use nd_base::Seconds;
use nd_http::route::ApiVersion;
use nd_text::split::{Delimiters, split};
use nd_timegroup::TimeGrouping;

use super::result::{Aggregation, AnswerOptions as _, GroupBy, Options, Pass};
use crate::error::ApiError;
use crate::names::{Format, options, options_names, time_grouping};
use crate::params::{Params, TimeWindow};

/// The longest list of label keys of one pass.
const MAX_LABEL_KEYS: usize = 10;

/// Patterns that select metrics. `None` selects all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    pub nodes: Option<String>,
    pub contexts: Option<String>,
    pub instances: Option<String>,
    pub dimensions: Option<String>,
    pub labels: Option<String>,
}

/// How the answer is delivered to the pages that load it as a script or a file. The strings go into a script and a
/// header, so they hold only letters, digits, dots, dashes and underscores.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JsonP {
    handler: Option<String>,
    filename: Option<String>,
    version: Option<String>,
    request_id: Option<String>,
}

fn harmless(text: &str) -> Option<String> {
    let keep = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    Some(
        text.chars()
            .map(|c| if keep(c) { c } else { '_' })
            .collect(),
    )
}

impl JsonP {
    fn parse(params: &Params, format: &mut Format) -> Self {
        let mut this = Self::default();
        for (name, value) in params.iter() {
            match name {
                "callback" => this.handler = harmless(value),
                "filename" => this.filename = harmless(value),
                "format" => *format = Format::from_name(value).unwrap_or(Format::Json),
                "tqx" => this.parse_tqx(value, format),
                _ => {}
            }
        }
        this
    }

    /// The options of the Google visualization API: `version:0.6;reqId:1;out:json`.
    fn parse_tqx(&mut self, tqx: &str, format: &mut Format) {
        let pairs = tqx
            .split(';')
            .filter_map(|p| p.trim_start_matches(':').split_once(':'));
        for (name, value) in pairs.filter(|(_, value)| !value.is_empty()) {
            match name {
                "version" => self.version = harmless(value),
                "reqId" => self.request_id = harmless(value),
                "out" => *format = Format::from_google(value),
                "responseHandler" => self.handler = harmless(value),
                "outFileName" => self.filename = harmless(value),
                _ => {}
            }
        }
    }

    pub(super) fn filename(&self) -> Option<&str> {
        self.filename.as_deref()
    }

    /// The text around an answer that is a script.
    pub(super) fn around(&self, format: Format, now: Seconds) -> Option<(String, &'static str)> {
        let handler = |default| self.handler.as_deref().unwrap_or(default);
        match format {
            Format::JsonP => Some((format!("{}(", handler("callback")), ");")),
            Format::DataSource => Some((
                format!(
                    "{}({{version:'{}',reqId:'{}',status:'ok',sig:'{now}',table:",
                    handler("google.visualization.Query.setResponse"),
                    self.version.as_deref().unwrap_or("0.6"),
                    self.request_id.as_deref().unwrap_or("0"),
                ),
                "});",
            )),
            _ => None,
        }
    }
}

/// A data request of any version.
#[derive(Clone, Debug, PartialEq)]
pub struct DataRequest {
    pub version: ApiVersion,
    /// What the summaries are about. v2 and v3 only.
    pub scope: Scope,
    /// What is queried, within the scope. In v1, `contexts` is `context`, `instances` is `chart` and `labels` is
    /// `chart_labels_filter`.
    pub select: Scope,
    pub alerts: Option<String>,
    pub window: TimeWindow,
    /// 0 for the default.
    pub timeout_ms: u64,
    pub time_group: TimeGrouping,
    pub time_group_options: String,
    /// Seconds; 0 for none.
    pub resampling: Seconds,
    pub tier: Option<usize>,
    pub options: Options,
    /// `None` in v1: one column per metric.
    pub group_by: Option<[Pass; 2]>,
    pub cardinality_limit: usize,
    /// v1: the label keys that the wrapper lists for each column.
    pub chart_label_key: Option<String>,
    pub format: Format,
    pub jsonp: JsonP,
}

impl DataRequest {
    /// The defaults of the version, for callers without a query string.
    pub fn new(version: ApiVersion) -> Self {
        let grouped = version != ApiVersion::V1;
        Self {
            version,
            scope: Scope::default(),
            select: Scope::default(),
            alerts: None,
            window: TimeWindow::default(),
            timeout_ms: 0,
            time_group: TimeGrouping::Average,
            time_group_options: String::new(),
            resampling: 0,
            tier: None,
            options: if grouped {
                Options::VIRTUAL_POINTS | Options::JSON_WRAP | Options::ANOMALY_RATES
            } else {
                Options::empty()
            },
            group_by: grouped.then(|| {
                [
                    Pass {
                        by: GroupBy::DIMENSION,
                        ..Pass::default()
                    },
                    Pass::default(),
                ]
            }),
            cardinality_limit: 0,
            chart_label_key: None,
            format: if grouped { Format::Json2 } else { Format::Json },
            jsonp: JsonP::default(),
        }
    }

    /// Reads the parameters of `version`. `tiers` is how many database tiers the daemon has.
    pub fn parse(version: ApiVersion, params: &Params, tiers: usize) -> Result<Self, ApiError> {
        let v1 = version == ApiVersion::V1;
        let mut this = Self::new(version);
        this.jsonp = JsonP::parse(params, &mut this.format);
        this.window = TimeWindow::parse(params);
        this.timeout_ms = params
            .int("timeout")
            .map_or(0, |t| t.try_into().unwrap_or(0));
        this.cardinality_limit = params.cardinality_limit();
        for list in params.all(&["options"]) {
            this.options |= options(list);
        }
        this.tier = params.tier(tiers);
        if this.tier.is_some() {
            this.options |= Options::SELECTED_TIER;
        } else if this.options.contains(Options::SELECTED_TIER) {
            // asked for as an option only, or with a tier there is not: the first one
            this.tier = Some(0);
        }

        let names = if v1 {
            ["group", "group_options", "gtime"]
        } else {
            ["time_group", "time_group_options", "time_resampling"]
        };
        this.time_group = time_grouping(params.get(names[0]));
        this.time_group_options = params.string(names[1]).unwrap_or_default();
        this.resampling = params.int(names[2]).map_or(0, |t| t.max(0));

        if v1 {
            this.parse_v1(params);
        } else {
            this.parse_v2(params);
        }
        this.time_group
            .check_options(&this.time_group_options)
            .map_err(|_| ApiError::bad_request("Invalid time-group condition."))?;
        let given = |s: &Option<String>| s.as_deref().is_some_and(|s| s != "*");
        if v1 && !given(&this.select.instances) && !given(&this.select.contexts) {
            return Err(ApiError::bad_request("No chart or context is given."));
        }
        Ok(this)
    }

    fn parse_v1(&mut self, params: &Params) {
        let dimensions: Vec<_> = params
            .all(&["dimension", "dim", "dimensions", "dims"])
            .collect();
        self.select = Scope {
            nodes: None,
            contexts: params.string("context"),
            instances: params.string("chart"),
            // C puts `|` before each, so a `*` here names every dimension, the hidden ones too
            dimensions: (!dimensions.is_empty()).then(|| format!("|{}", dimensions.join("|"))),
            labels: params.string("chart_labels_filter"),
        };
        self.chart_label_key = params.string("chart_label_key");
        if params.get("show_dimensions").is_some() {
            self.options |= Options::ALL_DIMENSIONS;
        }
    }

    fn parse_v2(&mut self, params: &Params) {
        self.select = Scope {
            nodes: params.string("nodes"),
            contexts: params.string("contexts"),
            instances: params.string("instances"),
            dimensions: params.string("dimensions"),
            labels: params.string("labels"),
        };
        self.alerts = params.string("alerts");
        self.scope = Scope {
            // dashboards that do not know the scope want summaries of what they select
            nodes: params
                .string("scope_nodes")
                .or_else(|| self.select.nodes.clone()),
            contexts: params
                .string("scope_contexts")
                .or_else(|| self.select.contexts.clone()),
            instances: params.string("scope_instances"),
            dimensions: params.string("scope_dimensions"),
            labels: params.string("scope_labels"),
        };

        let passes = parse_passes(params);
        // a group of different dimensions with positive and negative values would cancel them out
        let mixes = |p: &Pass| !p.by.is_empty() && !p.by.contains(GroupBy::DIMENSION);
        if passes.iter().any(mixes) || self.options.contains(Options::PERCENTAGE) {
            self.options |= Options::ABSOLUTE;
        }
        self.group_by = Some(passes);
        if self.options.contains(Options::DEBUG) {
            self.options.remove(Options::MINIFY);
        }
    }

    /// The `id` that the answers carry. `chart` is the name of the chart when the request was for one by its id.
    pub(super) fn id(&self, host: &str, chart: Option<&str>) -> String {
        let or_all = |s: &Option<String>| s.clone().unwrap_or_else(|| "*".to_string());
        let what = match (self.version, chart) {
            (ApiVersion::V1, Some(chart)) => format!(
                "chart://hosts:{host}/instance:{chart}/dimensions:{}",
                or_all(&self.select.dimensions)
            ),
            (ApiVersion::V1, None) => format!(
                "context://hosts:{host}/contexts:{}/instances:{}/dimensions:{}",
                or_all(&self.select.contexts),
                or_all(&self.select.instances),
                or_all(&self.select.dimensions)
            ),
            _ => format!(
                "data_v2://scope_nodes:{}/scope_contexts:{}/scope_instances:{}/scope_labels:{}/scope_dimensions:{}\
                 /nodes:{}/contexts:{}/instances:{}/labels:{}/dimensions:{}",
                or_all(&self.scope.nodes),
                or_all(&self.scope.contexts),
                or_all(&self.scope.instances),
                or_all(&self.scope.labels),
                or_all(&self.scope.dimensions),
                or_all(&self.select.nodes),
                or_all(&self.select.contexts),
                or_all(&self.select.instances),
                or_all(&self.select.labels),
                or_all(&self.select.dimensions)
            ),
        };
        let group = if self.version == ApiVersion::V1 {
            "group"
        } else {
            "time_group"
        };
        let mut id = format!(
            "{what}/after:{}/before:{}/points:{}/{group}:{}{}/options:{}",
            self.window.after,
            self.window.before,
            self.window.points,
            self.time_group.name(),
            self.time_group_options,
            options_names(self.options).collect::<Vec<_>>().join(",")
        );
        if self.resampling > 1 {
            id += &format!("/resampling:{}", self.resampling);
        }
        if let Some(tier) = self.tier {
            id += &format!("/tier:{tier}");
        }
        id
    }
}

/// `group_by`, `group_by_label` and `aggregation`: each may be repeated, once per pass, or name its pass as in
/// `group_by[1]`.
fn parse_passes(params: &Params) -> [Pass; 2] {
    let mut passes = [
        Pass {
            by: GroupBy::DIMENSION,
            ..Pass::default()
        },
        Pass::default(),
    ];
    let mut next = [0usize; 3];
    let last = passes.len() - 1;
    for (name, value) in params.iter() {
        let (name, index) = match name.strip_suffix(']').and_then(|n| n.split_once('[')) {
            Some((name, "0")) => (name, Some(0)),
            Some((name, "1")) => (name, Some(1)),
            Some(_) => continue,
            None => (name, None),
        };
        let kind = match name {
            "group_by" => 0,
            "group_by_label" => 1,
            "aggregation" => 2,
            _ => continue,
        };
        let index = index.unwrap_or_else(|| {
            let i = next[kind];
            next[kind] = (i + 1).min(last);
            i
        });
        let pass = &mut passes[index];
        match kind {
            0 => pass.by = GroupBy::parse(value),
            1 => pass.labels = label_keys(value),
            _ => pass.aggregation = Aggregation::parse(value),
        }
    }
    for pass in &mut passes {
        if !pass.labels.is_empty() {
            pass.by |= GroupBy::LABEL;
        }
    }
    if passes[0].by.is_empty() {
        passes[0].by = GroupBy::DIMENSION;
    }
    passes
}

fn label_keys(list: &str) -> Vec<String> {
    split(
        &mut list.as_bytes().to_vec(),
        Delimiters::GroupByLabel,
        MAX_LABEL_KEYS,
    )
    .into_iter()
    .map(|key| String::from_utf8_lossy(key).into_owned())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ApiVersion::{V1, V2, V3};

    fn parse(version: ApiVersion, query: &str) -> DataRequest {
        DataRequest::parse(version, &Params::new(query), 3).unwrap()
    }

    #[test]
    fn v1_needs_a_chart_or_context() {
        for query in ["", "chart=*", "after=-60"] {
            let error = DataRequest::parse(V1, &Params::new(query), 1).unwrap_err();
            assert_eq!(
                error,
                ApiError::bad_request("No chart or context is given.")
            );
        }
        let r = parse(
            V1,
            "chart=system.cpu&dim=user&dimensions=system&points=5&group=max&gtime=60",
        );
        assert_eq!(r.select.dimensions.as_deref(), Some("|user|system"));
        assert_eq!(
            (r.format, r.time_group, r.resampling),
            (Format::Json, TimeGrouping::Max, 60)
        );
        assert_eq!(r.group_by, None);
    }

    #[test]
    fn passes_by_order_and_by_index() {
        let r = parse(
            V2,
            "group_by=node&group_by=dimension&aggregation=sum&group_by_label[1]=a,b",
        );
        let [first, second] = r.group_by.unwrap();
        assert_eq!(
            (first.by, first.aggregation),
            (GroupBy::NODE, Aggregation::Sum)
        );
        assert_eq!(second.by, GroupBy::DIMENSION | GroupBy::LABEL);
        assert_eq!(second.labels, ["a", "b"]);
        assert!(r.options.contains(Options::ABSOLUTE));
        // a third one replaces the second
        let r = parse(V2, "group_by=node&group_by=instance&group_by=units");
        assert_eq!(r.group_by.unwrap()[1].by, GroupBy::UNITS);
    }

    #[test]
    fn v3_defaults() {
        let r = parse(V3, "contexts=system.cpu&options=debug,minify&tier=1");
        assert_eq!(r.format, Format::Json2);
        assert_eq!(r.scope.contexts.as_deref(), Some("system.cpu"));
        assert_eq!(r.scope.nodes, None);
        assert!(
            r.options
                .contains(Options::JSON_WRAP | Options::DEBUG | Options::SELECTED_TIER)
        );
        assert!(!r.options.intersects(Options::MINIFY | Options::ABSOLUTE));
        assert_eq!(parse(V3, "tier=3").tier, None);
        for query in ["options=selected-tier", "options=selected-tier&tier=3"] {
            assert_eq!(parse(V3, query).tier, Some(0), "{query}");
        }
    }

    #[test]
    fn script_parameters_are_harmless() {
        let r = parse(
            V1,
            "chart=a&callback=alert(1);x&tqx=reqId:7;out:json;version:'&filename=a\r\nb",
        );
        assert_eq!(r.format, Format::DataSource);
        assert_eq!(r.jsonp.filename(), Some("a__b"));
        let (before, after) = r.jsonp.around(r.format, 5).unwrap();
        assert_eq!(
            before,
            "alert_1__x({version:'_',reqId:'7',status:'ok',sig:'5',table:"
        );
        assert_eq!(after, "});");
    }
}
