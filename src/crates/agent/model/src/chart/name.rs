// SPDX-License-Identifier: GPL-3.0-or-later
//! Ids and names of charts. Alerts, dashboards and databases use them, so they are exactly those of the C daemon.

use nd_text::sanitize;

/// `RRD_ID_LENGTH_MAX`, with the zero byte that C needs.
const ID_SIZE: usize = 1200;
const NAME_SIZE: usize = 2048;

/// `type.part`, cut to what the databases take. It is not sanitized.
pub(super) fn full(type_id: &str, part: &str) -> String {
    let mut text = format!("{type_id}.{part}");
    text.truncate(cut(&text).len());
    text
}

/// The id that a chart gets when it is defined with `id`: whoever looks for it has the long one.
pub(crate) fn cut(id: &str) -> &str {
    id.get(..id.floor_char_boundary(ID_SIZE - 1)).unwrap_or(id)
}

/// The name for a chart that has the name `current`, empty when it has none. None when it must keep what it has, because
/// another chart uses the new name. Only the id of the chart itself gets a number to become free.
/// `rrdset_fix_name()` in C.
pub(super) fn pick(
    type_id: &str,
    id: &str,
    wanted: &str,
    current: &str,
    is_taken: impl Fn(&str) -> bool,
) -> Option<String> {
    let wanted = full(type_id, wanted);
    let name = String::from_utf8_lossy(&sanitize::chart_name(&wanted, NAME_SIZE)).into_owned();
    if name == current {
        return None;
    }
    if !is_taken(&name) {
        return Some(name);
    }
    if !current.is_empty() || wanted != id {
        return None;
    }
    (1_u32..)
        .map(|number| format!("{name}_{number}"))
        .find(|numbered| !is_taken(numbered))
}

/// Titles, units, families, contexts, plugins, modules and names of dimensions. `rrd_string_strdupz()` in C.
pub(super) fn description(text: &str) -> String {
    let clean = sanitize::text_sanitize(text, text.len() + 1, &sanitize::RRD_STRING, true, "");
    String::from_utf8_lossy(&clean.text).into_owned()
}
