// SPDX-License-Identifier: GPL-3.0-or-later
//! Every endpoint of every version, with what a client needs to use it.

use nd_http::route::ApiVersion::{self, V1, V2, V3};
use nd_http::{Acl, Lane};

use crate::access;

/// What a path stands for. Two paths with the same answers are the same endpoint; [`crate::Caller::version`] tells
/// the few differences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Endpoint {
    DataV1,
    WeightsV1,
    MetricCorrelations,
    AllMetrics,
    Chart,
    Charts,
    ContextV1,
    ContextsV1,
    PromqlQuery,
    PromqlQueryRange,
    PromqlLabels,
    PromqlLabelValues,
    PromqlSeries,
    PromqlMetadata,
    PromqlRules,
    PromqlAlerts,
    Alarms,
    AlarmsValues,
    AlarmLog,
    AlarmVariables,
    Variable,
    AlarmCount,
    Function,
    FunctionsV1,
    InfoV1,
    Aclk,
    MlInfo,
    Badge,
    Config,
    Registry,
    Manage,
    Data,
    Weights,
    Contexts,
    Search,
    Alerts,
    AlertTransitions,
    AlertConfig,
    Info,
    Nodes,
    NodeInstances,
    Versions,
    Progress,
    Functions,
    Claim,
    BearerProtection,
    BearerGetToken,
    StreamPath,
    Settings,
    StreamInfo,
    Me,
}

impl Endpoint {
    /// Where the endpoint runs. The light ones answer from a few facts, however much the agent stores, and wait for
    /// nobody: functions answer [later](crate::Reply::later).
    pub fn lane(self) -> Lane {
        match self {
            Self::Me
            | Self::Info
            | Self::InfoV1
            | Self::Aclk
            | Self::MlInfo
            | Self::Progress
            | Self::Registry
            | Self::Settings
            | Self::StreamInfo
            | Self::Manage
            | Self::BearerProtection
            | Self::Function
            | Self::Config => Lane::Light,
            _ => Lane::Heavy,
        }
    }

    pub const ALL: [Self; 51] = [
        Self::DataV1,
        Self::WeightsV1,
        Self::MetricCorrelations,
        Self::AllMetrics,
        Self::Chart,
        Self::Charts,
        Self::ContextV1,
        Self::ContextsV1,
        Self::PromqlQuery,
        Self::PromqlQueryRange,
        Self::PromqlLabels,
        Self::PromqlLabelValues,
        Self::PromqlSeries,
        Self::PromqlMetadata,
        Self::PromqlRules,
        Self::PromqlAlerts,
        Self::Alarms,
        Self::AlarmsValues,
        Self::AlarmLog,
        Self::AlarmVariables,
        Self::Variable,
        Self::AlarmCount,
        Self::Function,
        Self::FunctionsV1,
        Self::InfoV1,
        Self::Aclk,
        Self::MlInfo,
        Self::Badge,
        Self::Config,
        Self::Registry,
        Self::Manage,
        Self::Data,
        Self::Weights,
        Self::Contexts,
        Self::Search,
        Self::Alerts,
        Self::AlertTransitions,
        Self::AlertConfig,
        Self::Info,
        Self::Nodes,
        Self::NodeInstances,
        Self::Versions,
        Self::Progress,
        Self::Functions,
        Self::Claim,
        Self::BearerProtection,
        Self::BearerGetToken,
        Self::StreamPath,
        Self::Settings,
        Self::StreamInfo,
        Self::Me,
    ];
}

/// What a request needs before an endpoint sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    /// All of these features must be allowed to the client by the access lists.
    pub acl: Acl,
    /// All of these permissions must be given to the user.
    pub access: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Route {
    pub version: ApiVersion,
    pub path: &'static str,
    pub endpoint: Endpoint,
    pub rule: Rule,
    /// `path/anything` is also this endpoint.
    pub subpaths: bool,
}

/// Data that anonymous users see, unless the agent is protected by bearer tokens.
const fn data(acl: Acl) -> Rule {
    Rule {
        acl,
        access: access::ANONYMOUS_DATA,
    }
}

/// The endpoint is for everyone, or it checks by itself.
const OPEN: Rule = Rule {
    acl: Acl::NONE,
    access: access::NONE,
};
/// Protected by its own key.
const MANAGE: Rule = Rule {
    acl: Acl::MANAGEMENT,
    access: access::NONE,
};
/// These two are only for Netdata Cloud: no socket has the ACLK bit.
const PROTECT: Rule = Rule {
    acl: Acl::ACLK,
    access: access::SIGNED_ID
        | access::SAME_SPACE
        | access::VIEW_AGENT_CONFIG
        | access::EDIT_AGENT_CONFIG,
};
const TOKEN: Rule = Rule {
    acl: Acl::ACLK,
    access: access::SIGNED_ID | access::SAME_SPACE,
};

const fn route(version: ApiVersion, path: &'static str, endpoint: Endpoint, rule: Rule) -> Route {
    Route {
        version,
        path,
        endpoint,
        rule,
        subpaths: false,
    }
}

const fn with_subpaths(mut route: Route) -> Route {
    route.subpaths = true;
    route
}

pub const ROUTES: [Route; 73] = [
    route(V1, "data", Endpoint::DataV1, data(Acl::METRICS)),
    route(V1, "weights", Endpoint::WeightsV1, data(Acl::METRICS)),
    route(
        V1,
        "metric_correlations",
        Endpoint::MetricCorrelations,
        data(Acl::METRICS),
    ),
    route(V1, "allmetrics", Endpoint::AllMetrics, data(Acl::METRICS)),
    route(V1, "chart", Endpoint::Chart, data(Acl::METRICS)),
    route(V1, "charts", Endpoint::Charts, data(Acl::METRICS)),
    route(V1, "context", Endpoint::ContextV1, data(Acl::METRICS)),
    route(V1, "contexts", Endpoint::ContextsV1, data(Acl::METRICS)),
    route(V1, "query", Endpoint::PromqlQuery, data(Acl::METRICS)),
    route(
        V1,
        "query_range",
        Endpoint::PromqlQueryRange,
        data(Acl::METRICS),
    ),
    route(V1, "labels", Endpoint::PromqlLabels, data(Acl::METRICS)),
    with_subpaths(route(
        V1,
        "label",
        Endpoint::PromqlLabelValues,
        data(Acl::METRICS),
    )),
    route(V1, "series", Endpoint::PromqlSeries, data(Acl::METRICS)),
    route(V1, "metadata", Endpoint::PromqlMetadata, data(Acl::METRICS)),
    route(V1, "rules", Endpoint::PromqlRules, data(Acl::ALERTS)),
    route(V1, "alerts", Endpoint::PromqlAlerts, data(Acl::ALERTS)),
    route(V1, "alarms", Endpoint::Alarms, data(Acl::ALERTS)),
    route(
        V1,
        "alarms_values",
        Endpoint::AlarmsValues,
        data(Acl::ALERTS),
    ),
    route(V1, "alarm_log", Endpoint::AlarmLog, data(Acl::ALERTS)),
    route(
        V1,
        "alarm_variables",
        Endpoint::AlarmVariables,
        data(Acl::ALERTS),
    ),
    route(V1, "variable", Endpoint::Variable, data(Acl::ALERTS)),
    route(V1, "alarm_count", Endpoint::AlarmCount, data(Acl::ALERTS)),
    route(V1, "function", Endpoint::Function, data(Acl::FUNCTIONS)),
    route(V1, "functions", Endpoint::FunctionsV1, data(Acl::FUNCTIONS)),
    route(V1, "info", Endpoint::InfoV1, data(Acl::NODES)),
    route(V1, "aclk", Endpoint::Aclk, data(Acl::NODES)),
    route(V1, "ml_info", Endpoint::MlInfo, data(Acl::NODES)),
    route(V1, "badge.svg", Endpoint::Badge, data(Acl::BADGES)),
    route(V1, "config", Endpoint::Config, data(Acl::DYNCFG)),
    route(V1, "registry", Endpoint::Registry, OPEN),
    with_subpaths(route(V1, "manage", Endpoint::Manage, MANAGE)),
    route(V2, "data", Endpoint::Data, data(Acl::METRICS)),
    route(V2, "weights", Endpoint::Weights, data(Acl::METRICS)),
    route(V2, "contexts", Endpoint::Contexts, data(Acl::METRICS)),
    route(V2, "q", Endpoint::Search, data(Acl::METRICS)),
    route(V2, "alerts", Endpoint::Alerts, data(Acl::ALERTS)),
    route(
        V2,
        "alert_transitions",
        Endpoint::AlertTransitions,
        data(Acl::ALERTS),
    ),
    route(V2, "alert_config", Endpoint::AlertConfig, data(Acl::ALERTS)),
    route(V2, "info", Endpoint::Info, data(Acl::NONE)),
    route(V2, "nodes", Endpoint::Nodes, data(Acl::NODES)),
    route(
        V2,
        "node_instances",
        Endpoint::NodeInstances,
        data(Acl::NODES),
    ),
    route(V2, "versions", Endpoint::Versions, data(Acl::NODES)),
    route(V2, "progress", Endpoint::Progress, data(Acl::NONE)),
    route(V2, "functions", Endpoint::Functions, data(Acl::FUNCTIONS)),
    route(V2, "claim", Endpoint::Claim, OPEN),
    route(V2, "bearer_protection", Endpoint::BearerProtection, PROTECT),
    route(V2, "bearer_get_token", Endpoint::BearerGetToken, TOKEN),
    route(V3, "data", Endpoint::Data, data(Acl::METRICS)),
    route(V3, "weights", Endpoint::Weights, data(Acl::METRICS)),
    route(V3, "allmetrics", Endpoint::AllMetrics, data(Acl::METRICS)),
    route(V3, "context", Endpoint::ContextV1, data(Acl::METRICS)),
    route(V3, "contexts", Endpoint::Contexts, data(Acl::METRICS)),
    route(V3, "q", Endpoint::Search, data(Acl::METRICS)),
    route(V3, "badge.svg", Endpoint::Badge, data(Acl::BADGES)),
    route(V3, "alerts", Endpoint::Alerts, data(Acl::ALERTS)),
    route(
        V3,
        "alert_transitions",
        Endpoint::AlertTransitions,
        data(Acl::ALERTS),
    ),
    route(V3, "alert_config", Endpoint::AlertConfig, data(Acl::ALERTS)),
    route(V3, "variable", Endpoint::Variable, data(Acl::ALERTS)),
    route(V3, "info", Endpoint::Info, OPEN),
    route(V3, "nodes", Endpoint::Nodes, data(Acl::NODES)),
    route(
        V3,
        "node_instances",
        Endpoint::NodeInstances,
        data(Acl::NODES),
    ),
    route(V3, "stream_path", Endpoint::StreamPath, data(Acl::NODES)),
    route(V3, "versions", Endpoint::Versions, data(Acl::NONE)),
    route(V3, "progress", Endpoint::Progress, data(Acl::NONE)),
    route(V3, "function", Endpoint::Function, data(Acl::FUNCTIONS)),
    route(V3, "functions", Endpoint::Functions, data(Acl::FUNCTIONS)),
    route(V3, "config", Endpoint::Config, data(Acl::DYNCFG)),
    route(V3, "settings", Endpoint::Settings, data(Acl::DASHBOARD)),
    route(V3, "stream_info", Endpoint::StreamInfo, OPEN),
    route(V3, "claim", Endpoint::Claim, OPEN),
    route(V3, "bearer_protection", Endpoint::BearerProtection, PROTECT),
    route(V3, "bearer_get_token", Endpoint::BearerGetToken, TOKEN),
    route(V3, "me", Endpoint::Me, OPEN),
];

/// The route of `/api/vN/<path>` and what follows its name.
pub fn find(version: ApiVersion, path: &str) -> Option<(&'static Route, Option<&str>)> {
    let (name, subpath) = match path.split_once('/') {
        Some((name, rest)) => (name, Some(rest)),
        None => (path, None),
    };
    ROUTES
        .iter()
        .find(|r| r.version == version && r.path == name)
        .map(|r| (r, subpath))
}

/// The route of an endpoint, for callers that have no path. `None` when that version does not have it.
pub fn of(version: ApiVersion, endpoint: Endpoint) -> Option<&'static Route> {
    ROUTES
        .iter()
        .find(|r| r.version == version && r.endpoint == endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_path_is_there_once_and_every_endpoint_has_one() {
        for (i, a) in ROUTES.iter().enumerate() {
            assert!(
                ROUTES[i + 1..]
                    .iter()
                    .all(|b| (a.version, a.path) != (b.version, b.path)),
                "{a:?}"
            );
        }
        for endpoint in Endpoint::ALL {
            assert!([V1, V2, V3].into_iter().any(|v| of(v, endpoint).is_some()));
        }
    }

    #[test]
    fn only_these_are_open_to_everyone() {
        let open: Vec<_> = ROUTES
            .iter()
            .filter(|r| r.rule == OPEN)
            .map(|r| (r.version, r.path))
            .collect();
        assert_eq!(
            open,
            [
                (V1, "registry"),
                (V2, "claim"),
                (V3, "info"),
                (V3, "stream_info"),
                (V3, "claim"),
                (V3, "me")
            ]
        );
    }
}
