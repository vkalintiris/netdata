// SPDX-License-Identifier: GPL-3.0-or-later
//! What the Function shows of an adapter and no counter has: its state and its MTU. The counters name an interface after
//! the description of its adapter, with other characters where a name of a counter cannot have them.

use std::io;

#[derive(Clone, Debug)]
pub(super) struct Adapter {
    pub description: String,
    pub friendly_name: String,
    /// `IF_OPER_STATUS` of Windows.
    pub oper_status: i32,
    pub mtu: u32,
}

/// Asks for all adapters.
pub(super) type Source = fn() -> io::Result<Vec<Adapter>>;

#[cfg(windows)]
pub(super) fn of_this_machine() -> io::Result<Vec<Adapter>> {
    let adapters = nd_sys::windows::network_adapters()?;
    let adapter = |a: nd_sys::windows::Adapter| Adapter {
        description: a.description,
        friendly_name: a.friendly_name,
        oper_status: a.oper_status,
        mtu: a.mtu,
    };
    Ok(adapters.into_iter().map(adapter).collect())
}

/// Only Windows has them; a test gives its own.
#[cfg(not(windows))]
pub(super) fn of_this_machine() -> io::Result<Vec<Adapter>> {
    Ok(Vec::new())
}

/// Empty for a number that Windows does not name.
pub(super) fn oper_state(status: i32) -> &'static str {
    match status {
        1 => "up",
        2 => "down",
        3 => "testing",
        4 => "unknown",
        5 => "dormant",
        6 => "notpresent",
        7 => "lowerlayerdown",
        _ => "",
    }
}

fn is_instance_of(text: &str, instance: &str) -> bool {
    let as_counters_write_it = text.chars().map(|c| match c {
        '(' => '[',
        ')' => ']',
        '#' | '/' | '\\' => '_',
        other => other,
    });
    !text.is_empty() && as_counters_write_it.eq(instance.chars())
}

/// The adapter of an interface: by its description, else by its friendly name. None when two fit, as either could be it.
pub(super) fn find<'a>(adapters: &'a [Adapter], instance: &str) -> Option<&'a Adapter> {
    let by = |text: fn(&Adapter) -> &str| {
        let mut all = adapters
            .iter()
            .filter(move |a| is_instance_of(text(a), instance));
        (all.next(), all.next())
    };
    match by(|a| &a.description) {
        (None, _) => match by(|a| &a.friendly_name) {
            (found, None) => found,
            _ => None,
        },
        (found, None) => found,
        _ => None,
    }
}
