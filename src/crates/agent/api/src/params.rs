// SPDX-License-Identifier: GPL-3.0-or-later
//! The query string, split once, and the parameters that many endpoints share.

use nd_base::Seconds;
use nd_text::number::{str2l, str2ul};
use nd_text::{PrefixMode, SimplePattern};
use uuid::Uuid;

/// Lists that programs make have the names of all charts or nodes. C has no limit but the length of the URL.
const MAX_WORDS: usize = 10_000;

/// Whether a pattern has more than `limit` words.
pub(crate) fn more_words_than(pattern: &str, limit: usize) -> bool {
    // the shortest words take two bytes
    pattern.len() >= limit * 2
        && pattern
            .split(|c: char| matches!(c, ',' | '|') || c.is_ascii_whitespace())
            .filter(|word| !word.is_empty())
            .nth(limit)
            .is_some()
}

/// A UUID with or without hyphens. The nil one is nobody's.
pub(crate) fn uuid(text: &str) -> Option<Uuid> {
    nd_text::uuid::parse(text)
        .map(Uuid::from_bytes)
        .filter(|id| !id.is_nil())
}

/// Nothing for a parameter that is missing, empty or `*`: it leaves everything in.
pub(crate) fn pattern(text: Option<&str>) -> Option<SimplePattern> {
    SimplePattern::from_config(text?, PrefixMode::Exact, true)
}

/// The parameters of a request, in order. Parameters without a value do not count, as in C.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Params(Vec<(String, String)>);

impl Params {
    /// Splits a decoded query string, with or without its `?`. A value ends at the next `&`, also when that was
    /// encoded: the web server decodes the whole string first (`web_api_query_next_param()`).
    pub fn new(query: &str) -> Self {
        let pairs = query
            .strip_prefix('?')
            .unwrap_or(query)
            .split('&')
            .filter_map(|pair| {
                let (name, value) = pair.trim_start_matches('=').split_once('=')?;
                (!value.is_empty()).then(|| (name.to_string(), value.to_string()))
            })
            .collect();
        Self(pairs)
    }

    /// A parameter with more words than a list can sensibly have. Each word costs time for each name it is held
    /// against.
    pub(crate) fn too_long(&self) -> Option<&str> {
        let mut all = self.iter();
        all.find(|(_, value)| more_words_than(value, MAX_WORDS))
            .map(|(name, _)| name)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// The last one wins.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.any(&[name])
    }

    /// A parameter with several names: the last one of any of them wins.
    pub fn any(&self, names: &[&str]) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find(|(name, _)| names.contains(&name.as_str()))
            .map(|(_, value)| value.as_str())
    }

    /// Every value of a parameter that may be repeated.
    pub fn all<'a>(&'a self, names: &'a [&str]) -> impl Iterator<Item = &'a str> {
        self.iter()
            .filter(|(name, _)| names.contains(name))
            .map(|(_, value)| value)
    }

    /// The number at the start of the value; text that is not a number is 0.
    pub fn int(&self, name: &str) -> Option<i64> {
        self.get(name).map(|v| str2l(v.as_bytes()))
    }

    pub fn uint(&self, name: &str) -> Option<u64> {
        self.get(name).map(|v| str2ul(v.as_bytes()))
    }

    pub fn string(&self, name: &str) -> Option<String> {
        self.get(name).map(str::to_string)
    }

    /// `cardinality_limit`, or else `limit`, which does not count the row of the folded rest.
    pub fn cardinality_limit(&self) -> usize {
        let limit = match (self.uint("cardinality_limit"), self.uint("limit")) {
            (Some(n), _) => n,
            (None, Some(n)) if n != 0 => n.saturating_add(1),
            _ => 0,
        };
        usize::try_from(limit).unwrap_or(usize::MAX)
    }

    /// The database tier asked for. One the daemon does not have is ignored.
    pub fn tier(&self, tiers: usize) -> Option<usize> {
        self.uint("tier")
            .and_then(|t| usize::try_from(t).ok())
            .filter(|t| *t < tiers)
    }
}

/// `after`, `before` and `points`, as they came: small numbers are relative (see `nd_query::Window`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeWindow {
    pub after: Seconds,
    pub before: Seconds,
    /// 0 for the natural points of the data.
    pub points: usize,
}

/// Numbers within this distance of zero are relative times.
const RELATIVE_MAX: Seconds = nd_text::json::RELATIVE_TIME_MAX;

impl Default for TimeWindow {
    fn default() -> Self {
        Self {
            after: -600,
            before: 0,
            points: 0,
        }
    }
}

impl TimeWindow {
    /// The default is the last ten minutes.
    pub fn parse(params: &Params) -> Self {
        let default = Self::default();
        Self {
            after: params.int("after").unwrap_or(default.after),
            before: params.int("before").unwrap_or(default.before),
            points: params
                .uint("points")
                .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX)),
        }
    }

    /// Both ends are fixed times, so the answer does not change with the clock.
    pub fn is_absolute(&self) -> bool {
        let relative = |t: Seconds| (-RELATIVE_MAX..=RELATIVE_MAX).contains(&t);
        !relative(self.after) && !relative(self.before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_as_c_does() {
        let p = Params::new("?a=1&&b=&=c=3&d&a=2&e==5&f=x=y");
        assert_eq!(
            p.iter().collect::<Vec<_>>(),
            [
                ("a", "1"),
                ("c", "3"),
                ("a", "2"),
                ("e", "=5"),
                ("f", "x=y")
            ]
        );
        assert_eq!(p.get("a"), Some("2"));
        assert_eq!(p.any(&["a", "c"]), Some("2"));
        assert_eq!(p.all(&["a"]).collect::<Vec<_>>(), ["1", "2"]);
    }

    #[test]
    fn numbers_and_limits() {
        let p = Params::new("after=-60x&points=abc&limit=5&tier=7");
        assert_eq!(p.int("after"), Some(-60));
        assert_eq!(p.uint("points"), Some(0));
        assert_eq!(p.cardinality_limit(), 6);
        assert_eq!(
            Params::new("limit=5&cardinality_limit=3").cardinality_limit(),
            3
        );
        assert_eq!(p.tier(3), None);
        assert_eq!(p.tier(8), Some(7));
        assert!(!TimeWindow::parse(&p).is_absolute());
        assert!(
            TimeWindow {
                after: 1_700_000_000,
                before: 1_700_000_600,
                points: 0
            }
            .is_absolute()
        );
    }
}
