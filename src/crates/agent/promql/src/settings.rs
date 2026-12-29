// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-promql/src/interface.rs and `src/web/api/promql/api.c` (`read_configuration`) at 5e09cda807.
//! The `[promql]` section of `netdata.conf`.
use nd_config::Config;

const SECTION: &str = "promql";

/// The options of the engine. Each comment starts with the name in `netdata.conf`.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// `lookback delta`: how long a sample stays the current value of its series. Positive. A request may replace it.
    pub lookback_ms: i64,
    /// `default subquery step`: the step of a subquery that gives none, such as `x[1h:]`. Positive.
    pub subquery_step_ms: i64,
    /// `experimental functions`: accept the functions and aggregations that Prometheus calls experimental.
    pub experimental_functions: bool,
    /// `binary fill modifiers`: accept `fill`, `fill_left` and `fill_right`, which give a value to a series that has no
    /// match on the other side of a binary operation.
    pub binary_fill_modifiers: bool,
    /// `extended range selectors`: accept `anchored` and `smoothed`, which also use the samples next to a range.
    pub extended_range_selectors: bool,
    /// `start timestamps`: use the time at which a counter started. The daemon does not have it, so this changes only
    /// `start_timestamp()`, which returns 0 instead of nothing.
    pub start_timestamps: bool,
    /// `delayed metric name removal`: remove metric names at the end of the query, not in each function and operator.
    pub delayed_name_removal: bool,
    /// `pin window pages`: keep all pages of a range in memory that a query reads again, for speed. Without it, they come
    /// from the page cache or from the disk again.
    pub pin_window_pages: bool,
}

impl Settings {
    /// Reads the section once, at start. `is_parent` is what `netdata_conf_is_parent()` says in C: a parent keeps the
    /// pages by default.
    pub fn from_config(config: &Config, is_parent: bool) -> Self {
        let duration_ms = |name: &str, fallback: i64| {
            let mut value = config.get_duration_seconds(SECTION, name, fallback);
            if value <= 0 {
                tracing::error!(
                    "PromQL configuration '{name}' must be a positive duration, using the default"
                );
                value = fallback;
            }
            value.saturating_mul(1000)
        };
        let switch = |name: &str| config.get_bool(SECTION, name, false);
        Self {
            experimental_functions: switch("experimental functions"),
            binary_fill_modifiers: switch("binary fill modifiers"),
            extended_range_selectors: switch("extended range selectors"),
            start_timestamps: switch("start timestamps"),
            delayed_name_removal: switch("delayed metric name removal"),
            lookback_ms: duration_ms("lookback delta", 5 * 60),
            subquery_step_ms: duration_ms("default subquery step", 60),
            pin_window_pages: config.get_bool(SECTION, "pin window pages", is_parent),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names and the defaults are those of `read_configuration`.
    #[test]
    fn the_section_has_the_names_and_defaults_of_c() {
        let config = Config::new();
        let settings = Settings::from_config(&config, true);
        assert_eq!(settings.lookback_ms, 300_000);
        assert_eq!(settings.subquery_step_ms, 60_000);
        assert!(settings.pin_window_pages && !settings.experimental_functions);

        let config = Config::new();
        config.set(SECTION, "lookback delta", "2m");
        config.set(SECTION, "default subquery step", "0");
        config.set(SECTION, "experimental functions", "yes");
        config.set(SECTION, "pin window pages", "no");
        let settings = Settings::from_config(&config, true);
        assert_eq!(settings.lookback_ms, 120_000);
        assert_eq!(settings.subquery_step_ms, 60_000);
        assert!(settings.experimental_functions && !settings.pin_window_pages);
    }
}
