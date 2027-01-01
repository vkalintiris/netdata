// SPDX-License-Identifier: GPL-3.0-or-later
//! Chart tables of objects whose charts draw counters as they are: one line for a chart, and the list of the counters that
//! the lines name.

/// Makes the statics `$charts` and `$counters` from lines such as
///
/// ```text
/// rate "id", "family", priority, "units", "title": "dimension" = "Counter", "other" ("Its name") = "Other" * 1 / 1000;
/// ```
///
/// A chart is `rate`, `gauge`, `area` or `stacked` (both rates), or `stacked_gauge`. Its context is `contexts` followed by the id, or by what
/// is said with `"id" in "context"`. The getters `rates` and `gauges` read one counter of a [`Row`] by its name.
///
/// [`Row`]: nd_collect_framework::perf::Row
macro_rules! counter_charts {
    (
        type_id: $type_id:literal, contexts: $contexts:literal, rates: $rates:path, gauges: $gauges:path,
        static $charts:ident, $counters:ident;
        $($kind:ident $id:literal $(in $context:literal)?, $family:literal, $priority:literal, $units:literal, $title:literal:
            $($dim:literal $(($name:literal))? = $counter:literal $(* $multiplier:literal / $divisor:literal)?),+;)+
    ) => {
        static $charts: &[ChartDef<Row>] = &[$(ChartDef {
            type_id: $type_id,
            id: $id,
            context: concat!($contexts, counter_charts!(@context $id $($context)?)),
            family: $family,
            priority: $priority,
            units: $units,
            title: $title,
            dims: &[$(
                counter_charts!(
                    @$kind dim($dim)$(.named($name))?$(.scale($multiplier, $divisor))?,
                    $counter, $rates, $gauges
                )
            ),+],
            ..counter_charts!(@$kind)
        }),+];

        const $counters: &[&str] = &[$($($counter),+),+];
    };
    (@context $id:literal) => { $id };
    (@context $id:literal $context:literal) => { $context };
    (@rate) => { ChartDef::LINE };
    (@gauge) => { ChartDef::LINE };
    (@area) => { ChartDef::AREA };
    (@stacked) => { ChartDef::STACKED };
    (@stacked_gauge) => { ChartDef::STACKED };
    (@gauge $dim:expr, $counter:literal, $rates:path, $gauges:path) => {
        $dim.absolute(|r: &Row| $gauges(r, $counter))
    };
    (@stacked_gauge $dim:expr, $counter:literal, $rates:path, $gauges:path) => {
        counter_charts!(@gauge $dim, $counter, $rates, $gauges)
    };
    (@$rate:ident $dim:expr, $counter:literal, $rates:path, $gauges:path) => {
        $dim.incremental(|r: &Row| $rates(r, $counter))
    };
}

pub(super) use counter_charts;
