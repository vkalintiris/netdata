// SPDX-License-Identifier: GPL-3.0-or-later
//! What is known about one unit.

use std::collections::BTreeMap;

/// The unit types of systemd. Their order here is the order in which the table sorts units of the
/// same severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Service,
    Mount,
    Swap,
    Socket,
    Target,
    Device,
    Automount,
    Timer,
    Path,
    Slice,
    Scope,
}

impl Kind {
    pub(crate) fn from_suffix(suffix: &str) -> Option<Self> {
        Some(match suffix {
            "service" => Self::Service,
            "mount" => Self::Mount,
            "swap" => Self::Swap,
            "socket" => Self::Socket,
            "target" => Self::Target,
            "device" => Self::Device,
            "automount" => Self::Automount,
            "timer" => Self::Timer,
            "path" => Self::Path,
            "slice" => Self::Slice,
            "scope" => Self::Scope,
            _ => return None,
        })
    }

    /// The D-Bus interface with the properties of this type.
    pub(crate) fn interface(self) -> &'static str {
        match self {
            Self::Service => "org.freedesktop.systemd1.Service",
            Self::Mount => "org.freedesktop.systemd1.Mount",
            Self::Swap => "org.freedesktop.systemd1.Swap",
            Self::Socket => "org.freedesktop.systemd1.Socket",
            Self::Target => "org.freedesktop.systemd1.Target",
            Self::Device => "org.freedesktop.systemd1.Device",
            Self::Automount => "org.freedesktop.systemd1.Automount",
            Self::Timer => "org.freedesktop.systemd1.Timer",
            Self::Path => "org.freedesktop.systemd1.Path",
            Self::Slice => "org.freedesktop.systemd1.Slice",
            Self::Scope => "org.freedesktop.systemd1.Scope",
        }
    }
}

/// Which units have a property.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Holders {
    /// It is on the interface that all units share.
    EveryUnit,
    /// It is on the own interface of these types.
    Only(&'static [Kind]),
}

/// A property that the list of units does not have, so it is asked of each unit that has it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Property {
    /// Its name in systemd.
    pub(crate) name: &'static str,
    pub(crate) of: Holders,
}

/// The one property that also the severity needs. Not in systemd older than 246.
pub(crate) const FREEZER_STATE: Property = Property {
    name: "FreezerState",
    of: Holders::EveryUnit,
};

/// One unit, as systemd gave it. Strings that systemd left empty stay empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Unit {
    pub(crate) id: String,
    pub(crate) description: String,
    pub(crate) load_state: String,
    pub(crate) active_state: String,
    pub(crate) sub_state: String,
    pub(crate) following: String,
    pub(crate) path: String,
    pub(crate) job_id: u32,
    pub(crate) job_type: String,
    pub(crate) job_path: String,
    /// The values by the names of the properties. One is missing when the unit's type does not
    /// have it, or this version of systemd does not know it.
    pub(crate) properties: BTreeMap<&'static str, String>,
}

impl Unit {
    /// The part of the name after the last dot.
    pub(crate) fn suffix(&self) -> &str {
        self.id
            .rsplit_once('.')
            .map_or("unknown", |(_, suffix)| suffix)
    }

    pub(crate) fn kind(&self) -> Option<Kind> {
        Kind::from_suffix(self.suffix())
    }

    pub(crate) fn property(&self, property: &Property) -> Option<&str> {
        self.properties.get(property.name).map(String::as_str)
    }
}

/// Undoes the `\xNN` escapes of systemd, which it uses in unit names and in descriptions taken from
/// them (`dev-disk-by\x2dlabel-x.device`). The bytes may be parts of UTF-8 characters.
pub(crate) fn unescape(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        match escaped_byte(rest) {
            Some((byte, after)) => {
                out.push(byte);
                rest = after;
            }
            None => {
                out.push(first);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The byte of an escape at the start of `text`, and what follows it. A NUL stays escaped: it
/// would not be visible.
fn escaped_byte(text: &[u8]) -> Option<(u8, &[u8])> {
    let [b'\\', b'x', high, low, after @ ..] = text else {
        return None;
    };
    let digit = |c: &u8| char::from(*c).to_digit(16);
    let byte = u8::try_from(digit(high)? * 16 + digit(low)?).ok()?;
    (byte != 0).then_some((byte, after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_of_systemd_are_undone() {
        assert_eq!(unescape(r"a\x2db.device"), "a-b.device");
        assert_eq!(unescape(r"caf\xc3\xa9"), "café");
        assert_eq!(unescape(r"\x5c"), r"\");
        // Not escapes.
        for text in [r"a\x2", r"a\xzz", r"a\n", r"a\x00", "a\\"] {
            assert_eq!(unescape(text), text);
        }
    }

    #[test]
    fn the_type_is_the_suffix() {
        let unit = |id: &str| Unit {
            id: id.to_string(),
            ..Unit::default()
        };
        assert_eq!(unit("a.b.service").kind(), Some(Kind::Service));
        assert_eq!(unit("x.newkind").suffix(), "newkind");
        assert_eq!(unit("x.newkind").kind(), None);
        assert_eq!(unit("nodot").suffix(), "unknown");
    }
}
