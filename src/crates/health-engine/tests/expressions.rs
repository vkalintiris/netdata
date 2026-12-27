// SPDX-License-Identifier: GPL-3.0-or-later
//! The values of expressions, as the unit tests of the evaluator in C had them.

use netdata_health_engine::expression::Error::{self, Infinite, UnknownVariable, Unset};
use netdata_health_engine::expression::{Expression, Workspace};

fn variable(name: &[u8]) -> Option<f64> {
    Some(match std::str::from_utf8(name).ok()? {
        "var1" | "1var" => 42.0,
        "var2" => 24.0,
        "zero" => 0.0,
        "negative" => -10.0,
        "nan_var" => f64::NAN,
        "inf_var" => f64::INFINITY,

        "this" => 50.0,
        "this variable" | "var-with-hyphens" => 100.0,
        "_var" => 76.0,
        "1.var" => 77.0,
        "var.1" => 78.0,
        "var-1" => 79.0,
        "Core 0" => 25.0,
        "Core 1" | "Core1" => 35.0,
        "Core 2" | "Core 02" | "Core2" => 15.0,
        "Core 3" | "Core3" => 40.0,

        "status" | "WARNING" => 1.0,
        "CRITICAL" => 2.0,
        "green" => 30.0,
        "red" => 80.0,
        "last_collected_t" => 1713400000.0,
        "now" => 1713400030.0,
        "last_scrub" => 3600.0,

        "1hour_packet_drops_inbound" => 250.0,
        "1hour_packet_drops_outbound" => 150.0,
        "1m_ipv4_udp_receive_buffer_errors" => 5000.0,
        "10m_acquiring_requests" => 100.0,
        "active_processors" => 8.0,
        "bandwidth_1m_avg_of_now" => 1050.0,
        "bandwidth_1m_avg_of_previous_1m" => 1000.0,
        "sent" => 1000.0,
        "buffered" => 500.0,
        "offset" => -5.0,

        "mem" => 12000.0,
        "tcp_mem_pressure" => 10000.0,
        "tcp_mem_high" => 9000.0,
        "pidmax" => 32768.0,
        "arrays" => 128.0,
        "ipc.semaphores.arrays.max" | "ipc_semaphores_arrays_max" => 256.0,

        "avail" => 950.0,
        "system.ram.free" | "system.ram.swap" | "free" => 1000.0,
        "system.ram.used" => 2000.0,
        "system.ram.active" | "active" => 1500.0,
        "system.ram.cached" | "system.ram.wired" | "wired" => 500.0,
        "system.ram.inactive" | "inactive" => 400.0,
        "system.ram.buffers" | "buffers" => 300.0,
        "system.ram.cache" | "cache" => 800.0,
        "system.ram.laundry" | "laundry" | "used_ram_to_ignore" => 200.0,
        _ => return None,
    })
}

fn is_same(result: Result<f64, Error>, expected: Result<f64, Error>) -> bool {
    match (result, expected) {
        (Ok(number), Ok(expected)) => (number - expected).abs() <= 0.000001,
        _ => result == expected,
    }
}

fn check(cases: &[(&str, Result<f64, Error>)]) {
    let mut workspace = Workspace::default();
    for (text, expected) in cases {
        let expression = Expression::parse(text.as_bytes());
        let expression = expression.unwrap_or_else(|error| panic!("{text}: {error:?}"));
        let result = expression.evaluate(&mut workspace, variable);
        assert!(
            is_same(result, *expected),
            "{text}: {result:?}, not {expected:?}"
        );
    }
}

#[test]
fn arithmetic() {
    check(&[
        ("1 + 2", Ok(3.0)),
        ("5 - 3", Ok(2.0)),
        ("4 * 5", Ok(20.0)),
        ("10 / 2", Ok(5.0)),
        ("10 / 0", Err(Infinite)),
        ("-10", Ok(-10.0)),
        ("+5", Ok(5.0)),
        ("5 + -3", Ok(2.0)),
        ("5 * -3", Ok(-15.0)),
        ("1 + 2 * 3", Ok(7.0)),
        ("(1 + 2) * 3", Ok(9.0)),
        ("10.5 + 2.5", Ok(13.0)),
        ("10.5 * 2", Ok(21.0)),
        ("5.5 / 2", Ok(2.75)),
        ("1.5e2 + 2", Ok(152.0)),
        ("1+2*3+4", Ok(11.0)),
        ("abs(5)", Ok(5.0)),
        ("abs(-5)", Ok(5.0)),
        ("abs(0)", Ok(0.0)),
        ("abs($var1)", Ok(42.0)),
        ("abs($negative)", Ok(10.0)),
        ("abs(1 + -3)", Ok(2.0)),
        ("abs($var1 - $var2)", Ok(18.0)),
        ("abs(abs(-5))", Ok(5.0)),
    ]);
}

#[test]
fn comparisons() {
    check(&[
        ("1 == 1", Ok(1.0)),
        ("1 == 2", Ok(0.0)),
        ("1 != 2", Ok(1.0)),
        ("1 != 1", Ok(0.0)),
        ("5 > 3", Ok(1.0)),
        ("3 > 5", Ok(0.0)),
        ("3 < 5", Ok(1.0)),
        ("5 < 3", Ok(0.0)),
        ("5 >= 5", Ok(1.0)),
        ("5 >= 6", Ok(0.0)),
        ("5 <= 5", Ok(1.0)),
        ("5 <= 4", Ok(0.0)),
        ("3 > 2 > 1", Ok(0.0)),
    ]);
}

#[test]
fn logic_in_symbols_and_in_words() {
    check(&[
        ("1 && 1", Ok(1.0)),
        ("1 && 0", Ok(0.0)),
        ("0 && 1", Ok(0.0)),
        ("0 && 0", Ok(0.0)),
        ("1 || 1", Ok(1.0)),
        ("1 || 0", Ok(1.0)),
        ("0 || 1", Ok(1.0)),
        ("0 || 0", Ok(0.0)),
        ("!1", Ok(0.0)),
        ("!0", Ok(1.0)),
        ("!(1 && 0)", Ok(1.0)),
        ("1 && !0", Ok(1.0)),
        ("0 || !(1 && 0)", Ok(1.0)),
        ("1 AND 1", Ok(1.0)),
        ("1 AND 0", Ok(0.0)),
        ("0 AND 1", Ok(0.0)),
        ("0 AND 0", Ok(0.0)),
        ("1 OR 1", Ok(1.0)),
        ("1 OR 0", Ok(1.0)),
        ("0 OR 1", Ok(1.0)),
        ("0 OR 0", Ok(0.0)),
        ("NOT 1", Ok(0.0)),
        ("NOT 0", Ok(1.0)),
        ("NOT(1 AND 0)", Ok(1.0)),
        ("1 AND NOT 0", Ok(1.0)),
        ("0 OR NOT(1 AND 0)", Ok(1.0)),
        ("(1 AND 1) OR (0 AND 1)", Ok(1.0)),
        ("1 AND (0 || 1)", Ok(1.0)),
        ("(1 && 0) OR 1", Ok(1.0)),
        ("NOT (1 && 0) OR (NOT 0 AND 1)", Ok(1.0)),
        ("1 and 1", Ok(1.0)),
        ("0 or 1", Ok(1.0)),
        ("not 0", Ok(1.0)),
        ("1 And 0", Ok(0.0)),
        ("0 Or 1", Ok(1.0)),
        ("Not 1", Ok(0.0)),
    ]);
}

#[test]
fn names_of_variables() {
    check(&[
        ("$var1", Ok(42.0)),
        ("$var2", Ok(24.0)),
        ("$var1 + $var2", Ok(66.0)),
        ("$var1 * $var2", Ok(1008.0)),
        ("$var1 > $var2", Ok(1.0)),
        ("$var1 < $var2", Ok(0.0)),
        ("$var1 && $var2", Ok(1.0)),
        ("$zero && $var1", Ok(0.0)),
        ("${var1}", Ok(42.0)),
        ("${this variable}", Ok(100.0)),
        ("$unknown", Err(UnknownVariable)),
        ("$1var", Ok(42.0)),
        ("$1.var", Ok(77.0)),
        ("$var.1", Ok(78.0)),
        ("$var-1", Err(UnknownVariable)),
        ("${var-with-hyphens}", Ok(100.0)),
        ("$system.ram.free", Ok(1000.0)),
        ("$system.ram.used", Ok(2000.0)),
        ("$system.ram.cached", Ok(500.0)),
        ("$system.ram.buffers", Ok(300.0)),
        (
            "$avail * 100 / ($system.ram.used + $system.ram.cached + $system.ram.free + $system.ram.buffers)",
            Ok(25.0),
        ),
        ("$this", Ok(50.0)),
        ("${this}", Ok(50.0)),
        ("${this variable} * 2", Ok(200.0)),
        ("${this variable} > ${this}", Ok(1.0)),
        ("${this} + ${this variable}", Ok(150.0)),
        ("(${this variable} + ${this}) / 2", Ok(75.0)),
        ("(${this} > 0) ? ${this variable} : 0", Ok(100.0)),
        ("${1var}", Ok(42.0)),
        ("$_var", Ok(76.0)),
        ("${_var}", Ok(76.0)),
        ("${1.var}", Ok(77.0)),
        ("${var.1}", Ok(78.0)),
        ("${var-1}", Ok(79.0)),
    ]);
}

/// Unset is equal to unset, infinite to infinite, and 0 / 0 is infinite.
#[test]
fn unset_and_infinite_values() {
    check(&[
        ("$nan_var", Err(Unset)),
        ("$nan_var == 5", Ok(0.0)),
        ("$nan_var != 5", Ok(1.0)),
        ("$nan_var > 5", Ok(0.0)),
        ("$nan_var < 5", Ok(0.0)),
        ("$nan_var >= 5", Ok(0.0)),
        ("$nan_var <= 5", Ok(0.0)),
        ("$nan_var == $nan_var", Ok(1.0)),
        ("$nan_var != $nan_var", Ok(0.0)),
        ("$nan_var > $nan_var", Ok(0.0)),
        ("$nan_var < $nan_var", Ok(0.0)),
        ("$nan_var >= $nan_var", Ok(0.0)),
        ("$nan_var <= $nan_var", Ok(0.0)),
        ("$nan_var && 1", Ok(0.0)),
        ("$nan_var || 1", Ok(1.0)),
        ("$nan_var && 0", Ok(0.0)),
        ("$nan_var || 0", Ok(0.0)),
        ("!$nan_var", Ok(1.0)),
        ("($nan_var) ? 1 : 2", Ok(2.0)),
        (
            "($nan_var == nan or $nan_var == inf) ? (nan) : ($nan_var == 2)",
            Err(Unset),
        ),
        (
            "($inf_var == nan or $inf_var == inf) ? (nan) : ($inf_var == 2)",
            Err(Unset),
        ),
        ("$inf_var", Err(Infinite)),
        ("$inf_var == 5", Ok(0.0)),
        ("$inf_var != 5", Ok(1.0)),
        ("$inf_var > 5", Ok(1.0)),
        ("$inf_var < 5", Ok(0.0)),
        ("$inf_var >= 5", Ok(1.0)),
        ("$inf_var <= 5", Ok(0.0)),
        ("$inf_var == $inf_var", Ok(1.0)),
        ("$inf_var != $inf_var", Ok(0.0)),
        ("$inf_var > $inf_var", Ok(0.0)),
        ("$inf_var < $inf_var", Ok(0.0)),
        ("$inf_var >= $inf_var", Ok(1.0)),
        ("$inf_var <= $inf_var", Ok(1.0)),
        ("$inf_var && 1", Ok(1.0)),
        ("$inf_var || 1", Ok(1.0)),
        ("$inf_var && 0", Ok(0.0)),
        ("$inf_var || 0", Ok(1.0)),
        ("!$inf_var", Ok(0.0)),
        ("($inf_var) ? 1 : 2", Ok(1.0)),
        ("5 / 0", Err(Infinite)),
        ("-5 / 0", Err(Infinite)),
        ("0 / 0", Err(Infinite)),
        ("$inf_var == $nan_var", Ok(0.0)),
        ("$inf_var != $nan_var", Ok(1.0)),
        ("$inf_var > $nan_var", Ok(0.0)),
        ("$inf_var < $nan_var", Ok(0.0)),
        ("$inf_var >= $nan_var", Ok(0.0)),
        ("$inf_var <= $nan_var", Ok(0.0)),
        ("$inf_var && $nan_var", Ok(0.0)),
        ("$inf_var || $nan_var", Ok(1.0)),
        ("!$nan_var && $inf_var", Ok(1.0)),
        ("!$nan_var || !$inf_var", Ok(1.0)),
        ("$zero * $inf_var", Err(Infinite)),
        ("$zero / $zero", Err(Infinite)),
        ("($zero) ? 1 : 2", Ok(2.0)),
        ("0 && $nan_var", Ok(0.0)),
        ("1 || $nan_var", Ok(1.0)),
        ("0 && $inf_var", Ok(0.0)),
        ("1 || $inf_var", Ok(1.0)),
    ]);
}

#[test]
fn numbers_that_are_too_large() {
    check(&[
        ("1e308", Ok(1e308)),
        ("1e308 * 10", Err(Infinite)),
        ("1e308 + 1e308", Err(Infinite)),
        ("-1e308", Ok(-1e308)),
        ("-1e308 * 10", Err(Infinite)),
        ("-1e308 - 1e308", Err(Infinite)),
        ("1e308 * 1e308", Err(Infinite)),
        ("-1e308 * -1e308", Err(Infinite)),
        ("1e308 / 1e-308", Err(Infinite)),
        ("1e308 - 1e308", Ok(0.0)),
        ("(1e308 * 2) / 2", Err(Infinite)),
    ]);
}

/// `and` and `or` bind equally.
#[test]
fn operators_that_bind_tighter_go_first() {
    check(&[
        ("5 + 3 * 2", Ok(11.0)),
        ("5 * 3 + 2", Ok(17.0)),
        ("5 + 3 - 2", Ok(6.0)),
        ("5 - 3 + 2", Ok(4.0)),
        ("5 * 3 / 3", Ok(5.0)),
        ("5 / 5 * 3", Ok(3.0)),
        ("5 > 3 && 2 < 4 || 1 == 0", Ok(1.0)),
        ("5 > 3 && (2 < 4 || 1 == 0)", Ok(1.0)),
        ("5 > 3 || 2 < 4 && 1 == 0", Ok(0.0)),
        ("(5 > 3 || 2 < 4) && 1 == 0", Ok(0.0)),
        ("!5 > 3", Ok(0.0)),
        ("!(5 > 3)", Ok(0.0)),
        ("5 + 3 > 2 * 3", Ok(1.0)),
        ("5 + 3 > 2 * 4", Ok(0.0)),
        ("(5 > 3) ? (1 + 2) : (3 + 4)", Ok(3.0)),
        ("($var1 + $var2 * 2 > 80) ? 100 : 200", Ok(100.0)),
    ]);
}

#[test]
fn parentheses() {
    check(&[
        ("(5 + 3) * 2", Ok(16.0)),
        ("5 * (3 + 2)", Ok(25.0)),
        ("(5 + 3 * 2)", Ok(11.0)),
        ("((5 + 3) * 2)", Ok(16.0)),
        ("5 - (3 - 1)", Ok(3.0)),
        ("5 - 3 - 1", Ok(1.0)),
        ("(5 - 3) - 1", Ok(1.0)),
        ("5 / (2 * 2.5)", Ok(1.0)),
        ("(5 / 2) * 2.5", Ok(6.25)),
        ("$var1 * ($var2 + 6)", Ok(1260.0)),
        ("($var1 * $var2) + 6", Ok(1014.0)),
        ("!($var1 > $var2)", Ok(0.0)),
        ("!(0)", Ok(1.0)),
        ("5 > 3 && (2 < 1 || 3 > 1)", Ok(1.0)),
        ("(5 > 3 && 2 < 1) || 3 > 1", Ok(1.0)),
        ("5 > 3 && 2 < 1 || 3 > 1", Ok(1.0)),
        ("(5 > 3) && ((2 < 1) || (3 > 1))", Ok(1.0)),
        ("(((5))) + (((3)))", Ok(8.0)),
        ("abs(-($var1 - $var2))", Ok(18.0)),
        ("abs(-(($var1) - ($var2)))", Ok(18.0)),
        ("(5 > 3) ? ($var1 + $var2) : ($var1 - $var2)", Ok(66.0)),
        ("((5 > 3) ? $var1 : $var2) + 10", Ok(52.0)),
        ("    5    +    3    ", Ok(8.0)),
        ("5 + 3", Ok(8.0)),
    ]);
}

#[test]
fn signs_and_functions_in_each_other() {
    check(&[
        ("-(-5)", Ok(5.0)),
        ("-(-0)", Ok(0.0)),
        ("-(-$negative)", Ok(-10.0)),
        ("-(-$nan_var)", Err(Unset)),
        ("-(-$inf_var)", Err(Infinite)),
        ("+(-5)", Ok(-5.0)),
        ("+(-0)", Ok(0.0)),
        ("+($negative)", Ok(-10.0)),
        ("+($nan_var)", Err(Unset)),
        ("+($inf_var)", Err(Infinite)),
        ("+(+5)", Ok(5.0)),
        ("!(!0)", Ok(0.0)),
        ("!(!1)", Ok(1.0)),
        ("!(!$zero)", Ok(0.0)),
        ("!(!$negative)", Ok(1.0)),
        ("!(!$nan_var)", Ok(0.0)),
        ("!(!$inf_var)", Ok(1.0)),
        ("-(-(-5))", Ok(-5.0)),
        ("+(-(-5))", Ok(5.0)),
        ("-(-(-(-5)))", Ok(5.0)),
        ("!(!(!0))", Ok(1.0)),
        ("!(!(!1))", Ok(0.0)),
        ("abs(-abs(-5))", Ok(5.0)),
        ("abs(abs($negative))", Ok(10.0)),
        ("abs(abs($nan_var))", Err(Unset)),
        ("abs(abs($inf_var))", Err(Infinite)),
        ("abs(-(-5))", Ok(5.0)),
        ("abs(+(-5))", Ok(5.0)),
        ("abs(!0)", Ok(1.0)),
        ("abs(!1)", Ok(0.0)),
        ("-(!0)", Ok(-1.0)),
        ("-(!1)", Ok(0.0)),
        ("+(!0)", Ok(1.0)),
        ("+(!1)", Ok(0.0)),
        ("-(5 + -3)", Ok(-2.0)),
        ("+(5 + -3)", Ok(2.0)),
        ("!!(5 > 3)", Ok(1.0)),
        ("abs(-(5 - 10))", Ok(5.0)),
        ("-abs(-(5 - 10))", Ok(-5.0)),
    ]);
}

#[test]
fn conditions_in_conditions() {
    check(&[
        ("$var1 > 0 ? $var1 < 0 ? 1 : 2 : 3", Ok(2.0)),
        ("$var1 > 0 ? ( $var1 < 0 ? 1 : 2 ) : 3", Ok(2.0)),
        ("( $var1 > 0 ? $var1 < 0 ? 1 : 2 : 3 )", Ok(2.0)),
        ("($var1 > 0) ? (($var1 < 0) ? 1 : 2) : 3", Ok(2.0)),
        ("(($zero)) ? 0 : ((($var1)))", Ok(42.0)),
        ("$nonexistent + $var1", Err(UnknownVariable)),
        ("10 / ($zero - $zero)", Err(Infinite)),
    ]);
}

#[test]
fn long_expressions() {
    check(&[
        ("1 + 2 * 3 - 4 / 2", Ok(5.0)),
        ("(1 + 2) * (3 - 4) / 2", Ok(-1.5)),
        ("1 > 0 && 2 > 1", Ok(1.0)),
        ("1 > 0 || 0 > 1", Ok(1.0)),
        ("(1 > 0) ? 10 : 20", Ok(10.0)),
        ("(0 > 1) ? 10 : 20", Ok(20.0)),
        (
            "((($var1 + $var2) / 2) > 30) ? ($var1 * $var2) : ($var1 + $var2)",
            Ok(1008.0),
        ),
        ("5 + (!($var1 > 50) * 10)", Ok(15.0)),
        (
            "($var1 > $var2) ? ($var1 - $var2) : ($var2 - $var1)",
            Ok(18.0),
        ),
        (
            "(($zero > 0) ? $var1 : $var2) + (($zero < 0) ? $var1 : $var2)",
            Ok(48.0),
        ),
        ("(5 + 3 * 2) / (1 + 1) * 4 - 10", Ok(12.0)),
        ("((($var1 * 2) / 4) + (($var2 - 4) * 2)) / 10", Ok(6.1)),
        ("abs($negative) * 2 + $var1 / 2 - $var2", Ok(17.0)),
        (
            "($var1 > 40 && $var2 < 30) || ($var1 - $var2 > 10)",
            Ok(1.0),
        ),
        (
            "!($var1 < 40) && ($var2 > 20 || $zero < 1) && !($var1 == $var2)",
            Ok(1.0),
        ),
        (
            "(($var1 > $var2) ? ($var1 - $var2) : ($var2 - $var1)) > 15",
            Ok(1.0),
        ),
        (
            "($var1 + $var2) / 2 > ($var1 > $var2 ? $var2 : $var1)",
            Ok(1.0),
        ),
        (
            "(($var1 > $var2 ? 1 : 0) * 10 + (($var1 - $var2) / 3)) > 15",
            Ok(1.0),
        ),
        ("(1e308 - 1e308) * $var1 + $var2", Ok(24.0)),
        (
            "($var1 > 0 ? 1e308 : -1e308) * ($var1 < 0 ? 1 : 0)",
            Ok(0.0),
        ),
        ("(1e308 + 1e308 > 0) ? $var1 : $var2", Ok(42.0)),
        (
            "((((($var1 / 2) + ($var2 * 2)) - 10) * 2) / 4) + (($var1 > $var2) ? 5 : -5)",
            Ok(34.5),
        ),
        ("(abs($negative) > 5) ? $var1 : $var2", Ok(42.0)),
        ("(($var1 + $var2) / 2 > 30) ? 10 : 5", Ok(10.0)),
        ("$zero && (1 / $zero)", Ok(0.0)),
        ("1 || (1e308 * 1e308)", Ok(1.0)),
        ("($var1 < 0) ? (1 / $zero) : $var1", Ok(42.0)),
        ("($var2 > 100) ? (1e308 * 1e308) : $var2", Ok(24.0)),
    ]);
}

#[test]
fn expressions_of_alerts() {
    check(&[
        (
            "$10m_acquiring_requests >= 50 && $this < (($status == $CRITICAL) ? (80) : (50))",
            Ok(0.0),
        ),
        (
            "$10m_acquiring_requests >= 50 && $this < (($status == $CRITICAL) ? (95) : (85))",
            Ok(1.0),
        ),
        (
            "$10m_acquiring_requests >= 50 && $this < (($status >= $WARNING) ? (90) : (75))",
            Ok(1.0),
        ),
        (
            "$10m_acquiring_requests >= 50 && $this < (($status >= $WARNING) ? (99) : (95))",
            Ok(1.0),
        ),
        (
            "($10m_acquiring_requests > 120) ? ($this > (($status == $CRITICAL) ? ( 2 ) : ( 5 )) ) : ( 0 )",
            Ok(0.0),
        ),
        (
            "($10m_acquiring_requests > 120) ? ($this < (($status == $CRITICAL) ? ( 85 ) : ( 75 )) ) : ( 0 )",
            Ok(0.0),
        ),
        (
            "($10m_acquiring_requests > 120) ? ($this > (($status >= $WARNING) ? ( 10 ) : ( 30 )) ) : ( 0 )",
            Ok(0.0),
        ),
        (
            "($10m_acquiring_requests > 120) ? ($this > (($status >= $WARNING ) ? ( 1 ) : ( 20 )) ) : ( 0 )",
            Ok(0.0),
        ),
        (
            "($10m_acquiring_requests>120)?($this>(($status>=$WARNING)?(1):(20))):(0)",
            Ok(0.0),
        ),
        (
            "($active + $wired + $laundry + $buffers - $used_ram_to_ignore) * 100 / ($active + $wired + $laundry + $buffers - $used_ram_to_ignore + $cache + $free + $inactive)",
            Ok(51.111111),
        ),
        (
            "(${Core 0} + ${Core 1} + ${Core 2} + ${Core 3}) / 4",
            Ok(28.75),
        ),
        ("${Core 0} > 15", Ok(1.0)),
        (
            "${Core 0} > 15 OR ${Core 1} > 15 OR ${Core 02} > 15 OR ${Core 3} > 15",
            Ok(1.0),
        ),
        (
            "${Core 0} > 15 OR ${Core 1} > 15 OR ${Core 02} > 15 OR ${Core 3} > 60",
            Ok(1.0),
        ),
        (
            "${Core 0} > 15 OR $Core1 > 55 OR $Core2 > 55 OR $Core3 > 55",
            Ok(1.0),
        ),
        (
            "(($1hour_packet_drops_inbound != nan AND $this > 0) ? ($1hour_packet_drops_inbound * 100 / $this) : (0))",
            Ok(500.0),
        ),
        (
            "(($1hour_packet_drops_outbound != nan AND $this > 0) ? ($1hour_packet_drops_outbound * 100 / $this) : (0))",
            Ok(300.0),
        ),
        (
            "(($1m_ipv4_udp_receive_buffer_errors != nan AND $this > 30000) ? ($1m_ipv4_udp_receive_buffer_errors * 100 / $this) : (0))",
            Ok(0.0),
        ),
        (
            "($active_processors == nan or $active_processors == 0) ? (nan) : (($active_processors < 2) ? (2) : ($active_processors))",
            Ok(8.0),
        ),
        (
            "($active_processors == nan or $active_processors == inf or $active_processors < 2) ? (2) : ($active_processors)",
            Ok(8.0),
        ),
        (
            "($active_processors == nan or $active_processors == inf or $active_processors < 2) ? (2) : ($active_processors / 1.2)",
            Ok(6.666666666666667),
        ),
        ("$last_collected_t < $now - 60", Ok(0.0)),
        ("$last_scrub > (15*60*60)", Ok(0.0)),
        (
            "$mem > (($status == $CRITICAL) ? ($tcp_mem_pressure) : ($tcp_mem_high * 0.9))",
            Ok(1.0),
        ),
        (
            "$mem > (($status >= $WARNING) ? ($tcp_mem_pressure * 0.8) : ($tcp_mem_pressure))",
            Ok(1.0),
        ),
        (
            "$avail * 100 / ($system.ram.free + $system.ram.active + $system.ram.inactive + $system.ram.wired + $system.ram.cache + $system.ram.laundry + $system.ram.buffers)",
            Ok(20.212766),
        ),
        (
            "$avail * 100 / ($system.ram.used + $system.ram.cached + $system.ram.free + $system.ram.buffers + $system.ram.swap)",
            Ok(19.791667),
        ),
        (
            "($this != 0) || ($status == $CRITICAL && abs($sent) == 0)",
            Ok(1.0),
        ),
        (
            "abs($bandwidth_1m_avg_of_now - $bandwidth_1m_avg_of_previous_1m) * 100 / $bandwidth_1m_avg_of_previous_1m",
            Ok(5.0),
        ),
        ("abs($offset)", Ok(5.0)),
        ("abs($sent) * 100 / abs($buffered)", Ok(200.0)),
        ("$active * 100 / $pidmax", Ok(4.577637)),
        ("$arrays * 100 / $ipc.semaphores.arrays.max", Ok(50.0)),
        ("$arrays * 100 / $ipc_semaphores_arrays_max", Ok(50.0)),
        (
            "$netdata.uptime.uptime > 30 AND $this > 0 and $this < 24",
            Ok(0.0),
        ),
        ("($this > $green OR $var1 > $red) and $this > 2", Ok(1.0)),
        ("$var1 > 40 AND $var2 < 30", Ok(1.0)),
        ("$var1 > 40 OR $var2 < 30", Ok(1.0)),
        ("NOT($var1 < 40 AND $var2 > 20)", Ok(1.0)),
        ("$var1 > 40 AND ($var2 < 30 || $this > 45)", Ok(1.0)),
        ("($var1 > 30 && $var2 < 30) OR $this > 45", Ok(1.0)),
        ("$hardcoded_var", Err(UnknownVariable)),
    ]);
}

#[test]
fn what_is_no_expression() {
    for text in [
        "",
        " ",
        "\t\n",
        "$",
        "${",
        "$}",
        "${}",
        "bad/syntax",
        "true",
        "false",
        "$this variable",
        "$this + variable",
        "${this variable",
        "(${label:host} != \"wg-manage-lte\") AND ($this > $green OR $this > $red)",
    ] {
        let expression = Expression::parse(text.as_bytes());
        assert!(expression.is_err(), "{text:?}: {expression:?}");
    }
}

#[test]
fn the_source_and_the_printed_text() {
    let (expression, printed) = Expression::parse_and_print(b"1 + 2").expect("an expression");
    assert_eq!(expression.source(), b"1 + 2");
    assert!(!printed.is_empty());
}

#[test]
fn a_constant_takes_the_place_of_a_variable() {
    let six = "$test_var + ${test_var} + $test_var + ${test_var} + $test_var + ${test_var}";
    for (text, name, number, source, expected) in [
        ("$test_var + 10", "test_var", 42.0, "42 + 10", Ok(52.0)),
        ("${test_var} * 2", "test_var", 42.0, "42 * 2", Ok(84.0)),
        (
            six,
            "test_var",
            42.0,
            "42 + 42 + 42 + 42 + 42 + 42",
            Ok(252.0),
        ),
        (
            "($test_var > 30) ? (${test_var} * 2) : ($test_var / 2)",
            "test_var",
            42.0,
            "(42 > 30) ? (42 * 2) : (42 / 2)",
            Ok(84.0),
        ),
        ("33 + 33", "test_var", 42.0, "33 + 33", Ok(66.0)),
        // the name is the start of others, and with them the text would be too long
        (
            "$test_var + $test_var + $test",
            "test",
            123456789.0,
            "$test_var + $test_var + $test",
            Err(UnknownVariable),
        ),
        ("$test_var * 10", "test_var", -5.0, "-5 * 10", Ok(-50.0)),
        (
            "$test_var / 10",
            "test_var",
            123.456,
            "123.456 / 10",
            Ok(12.3456),
        ),
        ("abs($test_var)", "test_var", -42.0, "abs(-42)", Ok(42.0)),
        (
            "$test_var + 10",
            "test_var",
            f64::NAN,
            "nan + 10",
            Err(Unset),
        ),
        (
            "$test_var + 10",
            "test_var",
            f64::INFINITY,
            "inf + 10",
            Err(Infinite),
        ),
        (
            "$test_var + 10",
            "",
            42.0,
            "$test_var + 10",
            Err(UnknownVariable),
        ),
        (
            "$hardcoded_var",
            "hardcoded_var",
            123.456,
            "123.456",
            Ok(123.456),
        ),
    ] {
        let mut expression = Expression::parse(text.as_bytes()).expect(text);
        expression.set_constant(name.as_bytes(), number);
        assert_eq!(String::from_utf8_lossy(expression.source()), source);
        let result = expression.evaluate(&mut Workspace::default(), |_| None);
        assert!(
            is_same(result, expected),
            "{text}: {result:?}, not {expected:?}"
        );
    }
}
