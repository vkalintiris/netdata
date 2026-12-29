// SPDX-License-Identifier: GPL-3.0-or-later
//! The `options` of data and weights. C: `rrdr_options.c`.

use super::{bits, contexts};
use crate::data::{AnswerOptions as _, Options};

/// In the order the answers echo them.
const NAMES: [(&str, u8); 48] = [
    ("nonzero", 0),
    ("flip", 1),
    ("reversed", 1),
    ("reverse", 1),
    ("jsonwrap", 12),
    ("min2max", 3),
    ("average", 4),
    ("min", 5),
    ("max", 6),
    ("ms", 8),
    ("milliseconds", 8),
    ("absolute", 2),
    ("abs", 2),
    ("absolute_sum", 2),
    ("absolute-sum", 2),
    ("display_absolute", 16),
    ("display-absolute", 16),
    ("seconds", 7),
    ("null2zero", 9),
    ("objectrows", 10),
    ("google_json", 11),
    ("google-json", 11),
    ("percentage", 14),
    ("unaligned", 15),
    ("match_ids", 17),
    ("match-ids", 17),
    ("match_names", 18),
    ("match-names", 18),
    ("anomaly-bit", 21),
    ("selected-tier", 24),
    ("raw", 22),
    ("jw-anomaly-rates", 23),
    ("natural-points", 19),
    ("virtual-points", 20),
    ("all-dimensions", 25),
    ("details", 26),
    ("debug", 27),
    ("plan", 27),
    ("minify", 28),
    ("group-by-labels", 29),
    ("label-quotes", 13),
    ("minimal-stats", 30),
    ("minimal", 30),
    ("long-json-keys", 31),
    ("long-keys", 31),
    ("mcp-info", 32),
    ("rfc3339", 33),
    ("cardinality-limit-all", 34),
];

pub fn options(list: &str) -> Options {
    Options::from_bits_retain(bits(&NAMES, list))
}

/// One name for each option that is set.
pub fn options_names(options: Options) -> impl Iterator<Item = &'static str> {
    let mut seen = 0u64;
    NAMES.iter().filter_map(move |(name, bit)| {
        let bit = 1u64 << bit;
        let new = options.bits() & bit != 0 && seen & bit == 0;
        seen |= bit;
        new.then_some(*name)
    })
}

/// What a data request says about the parts of its answer that the contexts API writes.
pub fn contexts_of_data(options: Options) -> contexts::ContextsOptions {
    use contexts::ContextsOptions as C;
    [
        (Options::MINIFY, C::MINIFY),
        (Options::DEBUG, C::DEBUG),
        (Options::RFC3339, C::RFC3339),
        (Options::LONG_JSON_KEYS, C::LONG_JSON_KEYS),
    ]
    .into_iter()
    .filter(|(from, _)| options.contains(*from))
    .fold(C::empty(), |all, (_, to)| all | to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_by_any_name() {
        let o = options("abs,nonzero|jsonwrap  plan,unknown");
        assert_eq!(
            o,
            Options::ABSOLUTE | Options::NONZERO | Options::JSON_WRAP | Options::DEBUG
        );
        assert_eq!(
            options_names(o).collect::<Vec<_>>(),
            ["nonzero", "jsonwrap", "absolute", "debug"]
        );
    }
}
