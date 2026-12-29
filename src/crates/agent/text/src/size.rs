// SPDX-License-Identifier: GPL-3.0-or-later
//! Sizes in bytes (`1.5GiB`) and counts of entries (`10K`), as written in configuration files.

use crate::cstr::{at, skip_spaces, until_nul};
use crate::number::strtod;

#[derive(Clone, Copy)]
struct Unit {
    name: &'static str,
    base: u8,
    /// Used by formatting.
    formatter: bool,
    multiplier: u64,
}

const fn u(name: &'static str, base: u8, formatter: bool, multiplier: u64) -> Unit {
    Unit {
        name,
        base,
        formatter,
        multiplier,
    }
}

const K: u64 = 1000;
const KI: u64 = 1024;

/// From smaller to bigger, which formatting relies on.
static SIZE_UNITS: [Unit; 17] = [
    u("B", 2, true, 1),
    u("k", 10, false, K),
    u("K", 10, true, K),
    u("KB", 10, false, K),
    u("KiB", 2, true, KI),
    u("M", 10, true, K * K),
    u("MB", 10, false, K * K),
    u("MiB", 2, true, KI * KI),
    u("G", 10, true, K * K * K),
    u("GB", 10, false, K * K * K),
    u("GiB", 2, true, KI * KI * KI),
    u("T", 10, true, K * K * K * K),
    u("TB", 10, false, K * K * K * K),
    u("TiB", 2, true, KI * KI * KI * KI),
    u("P", 10, true, K * K * K * K * K),
    u("PB", 10, false, K * K * K * K * K),
    u("PiB", 2, true, KI * KI * KI * KI * KI),
];

/// The C multipliers from `Z` up overflow 64 bits; they wrap the same way here.
static ENTRY_UNITS: [Unit; 10] = {
    const E: u64 = K * K * K * K * K * K;
    const Z: u64 = E.wrapping_mul(K);
    [
        u("", 10, true, 1),
        u("k", 10, false, K),
        u("K", 10, true, K),
        u("M", 10, true, K * K),
        u("G", 10, true, K * K * K),
        u("T", 10, true, K * K * K * K),
        u("P", 10, true, K * K * K * K * K),
        u("E", 10, true, E),
        u("Z", 10, true, Z),
        u("Y", 10, true, Z.wrapping_mul(K)),
    ]
};

fn find(units: &'static [Unit], name: &[u8]) -> Option<usize> {
    units.iter().position(|x| x.name.as_bytes() == name)
}

fn find_or_first(units: &'static [Unit], name: &str) -> Option<usize> {
    if name.is_empty() {
        Some(0)
    } else {
        find(units, until_nul(name.as_bytes()))
    }
}

/// A parsed number with its unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parsed {
    pub value: u64,
    /// The unit had extra characters that were ignored, as in `50GiBs`. The C daemon warns about sizes like that.
    pub unit_truncated: bool,
}

fn parse_with(units: &'static [Unit], text: &[u8], default_unit: &str) -> Option<Parsed> {
    let text = until_nul(text);
    if text.is_empty() {
        return None;
    }
    let default = &units[find_or_first(units, default_unit)?];

    let s = skip_spaces(text, 0);
    if &text[s..] == b"off" {
        return Some(Parsed {
            value: 0,
            unit_truncated: false,
        });
    }

    let (number, used) = strtod(&text[s..]);
    if used == 0 || number < 0.0 {
        return None;
    }

    let start = skip_spaces(text, s + used);
    let mut end = start;
    while at(text, end).is_ascii_alphabetic() {
        end += 1;
    }
    let length = end - start;
    let (unit, truncated) = if length == 0 {
        (default, false)
    } else {
        (
            &units[find(units, &text[start..start + length.min(3)])?],
            length > 3,
        )
    };

    let raw = (number * unit.multiplier as f64).round();
    if !(raw.is_finite() && raw >= 0.0 && raw < 2f64.powi(64)) {
        return None;
    }
    let raw = raw as u64;
    let m = default.multiplier;
    let value = (raw / m) + u64::from(raw % m >= m - m / 2);

    Some(Parsed {
        value,
        unit_truncated: truncated,
    })
}

/// `size_parse()`: the result is in `default_unit` (`B`, `KiB`, `MiB`, …), which also applies to bare numbers.
pub fn parse(text: impl AsRef<[u8]>, default_unit: &str) -> Option<Parsed> {
    parse_with(&SIZE_UNITS, text.as_ref(), default_unit)
}

/// `entries_parse()`, with `""`, `K`, `M`, … as units.
pub fn parse_entries(text: impl AsRef<[u8]>, default_unit: &str) -> Option<u64> {
    parse_with(&ENTRY_UNITS, text.as_ref(), default_unit).map(|p| p.value)
}

fn two_decimals(value: u64, multiplier: u64) -> f64 {
    (value as f64 / multiplier as f64 * 100.0).round() / 100.0
}

fn format_with(units: &'static [Unit], value: u64, unit: &str, accurate: bool) -> Option<String> {
    if value == 0 {
        return Some("off".to_string());
    }
    let own = find_or_first(units, unit)?;
    let default = units[own];
    let bytes = value.wrapping_mul(default.multiplier);

    let mut best = default;
    for (i, x) in units.iter().enumerate() {
        if x.base != default.base
            || x.multiplier < default.multiplier
            || (!x.formatter && i != own)
            || (bytes < x.multiplier && i != own)
        {
            continue;
        }
        let converted = two_decimals(bytes, x.multiplier);
        let back = (converted * x.multiplier as f64).round();
        let exact = back < 2f64.powi(64) && back as u64 == bytes;
        if converted > 1.0 && (!accurate || exact) {
            best = *x;
        }
    }

    let converted = two_decimals(bytes, best.multiplier);
    // the AMD64 cast of C gives 0 from 2^64 up
    let whole = |v: f64| v < 2f64.powi(64) && v == (v as u64) as f64;
    let decimals = if whole(converted) {
        0
    } else if whole(converted * 10.0) {
        1
    } else {
        2
    };
    Some(format!("{converted:.decimals$}{}", best.name))
}

/// `size_snprintf()`: `value` is in `unit`; the largest unit of the same base that shows it with at most two
/// decimals is used. With `accurate`, only a unit that loses nothing. Zero is `off`; `None` is an unknown unit.
pub fn format(value: u64, unit: &str, accurate: bool) -> Option<String> {
    format_with(&SIZE_UNITS, value, unit, accurate)
}

/// `entries_snprintf()`.
pub fn format_entries(value: u64, unit: &str, accurate: bool) -> Option<String> {
    format_with(&ENTRY_UNITS, value, unit, accurate)
}

#[cfg(test)]
mod tests;
