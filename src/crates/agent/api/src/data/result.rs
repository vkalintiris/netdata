// SPDX-License-Identifier: GPL-3.0-or-later
//! The result of a query, as `nd-query` gives it, and the options that only the answers know.

pub use nd_query::{
    Aggregation, Alert, AlertCounts, AlertStatus, Cardinality, Column, Context, ContextSummary,
    Counts, DbStats, DimFlags, DimensionSummary, GroupBy, Instance, InstanceSummary, LabelSummary,
    LabelValueSummary, MetricReport, Node, NodeSummary, Options, Pass, Reduced, Stats, Summary,
    Table, TierStats, Trimming, ValueFlags, Window, reduce,
};

macro_rules! writer_options {
    ($($name:ident = $bit:literal,)*) => {
        /// The options of `RRDR_OPTIONS` that the engine passes through, with their bit numbers. Import this trait to
        /// write `Options::JSON_WRAP`.
        pub trait AnswerOptions {
            $(const $name: Options;)*
        }
        impl AnswerOptions for Options {
            $(const $name: Options = Options::from_bits_retain(1 << $bit);)*
        }
    };
}

writer_options! {
    REVERSED = 1,
    SECONDS = 7,
    MILLISECONDS = 8,
    OBJECT_ROWS = 10,
    GOOGLE_JSON = 11,
    JSON_WRAP = 12,
    LABEL_QUOTES = 13,
    DISPLAY_ABSOLUTE = 16,
    MATCH_IDS = 17,
    MATCH_NAMES = 18,
    ANOMALY_RATES = 23,
    SELECTED_TIER = 24,
    ALL_DIMENSIONS = 25,
    DETAILS = 26,
    DEBUG = 27,
    MINIFY = 28,
    MINIMAL_STATS = 30,
    LONG_JSON_KEYS = 31,
    MCP_INFO = 32,
    RFC3339 = 33,
    CARDINALITY_LIMIT_ALL = 34,
}
