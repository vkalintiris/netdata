// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected values printed by a C program built from the functions of `line_splitter.h`, `inlined.h` and `buffer.h`.

use nd_plugin_proto::Words;
use nd_plugin_proto::number::{
    Encoding, f64_prefix, i64_encoded, push_f64, push_i64, push_u64, u64_encoded,
};

fn words(line: &[u8]) -> Vec<&[u8]> {
    Words::pluginsd(line).collect()
}

#[test]
fn lines_are_split_into_words_as_in_c() {
    let cases: &[(&[u8], &[&[u8]])] = &[
        (b"", &[]),
        (b" \t=\n", &[]),
        (b"SET a = 1\n", &[b"SET", b"a", b"1"]),
        (b"a 'b c' \"d=e\"\n", &[b"a", b"b c", b"d=e"]),
        (b"a ''  \"\" b", &[b"a", b"", b"", b"b"]),
        (b"\"a\"b\"c d\"", &[b"a", b"b\"c", b"d\""]),
        (b"a\\ b c\\", &[b"a\\ b", b"c\\"]),
        (b"a 'b\\' c' d", &[b"a", b"b\\' c", b"d"]),
        (b"a 'open\n", &[b"a", b"open\n"]),
        (b"'", &[b""]),
        (b"a '", &[b"a"]),
        (b"a b\0 c", &[b"a", b"b"]),
        (b"it's x", &[b"it's", b"x"]),
    ];
    for (line, expected) in cases {
        assert_eq!(
            words(line),
            *expected,
            "{:?}",
            String::from_utf8_lossy(line)
        );
    }
    let many = "w ".repeat(40);
    assert_eq!(words(many.as_bytes()).len(), 30);
    assert_eq!(
        Words::whitespace(b"a=b c").collect::<Vec<_>>(),
        [&b"a=b"[..], b"c"]
    );
}

#[test]
fn integers_are_read_as_in_c() {
    for (text, unsigned, signed) in [
        ("#BA", 64, 64),
        ("-#BA", 0, -64),
        ("0x1f", 31, 31),
        ("-0x1F", 0, -31),
        ("  12abc", 12, 12),
        ("18446744073709551617", 1, 1),
        ("-9223372036854775808", 0, i64::MIN),
        ("#P//////////", u64::MAX, -1),
        ("", 0, 0),
        ("0X1F", 0, 0),
    ] {
        assert_eq!(u64_encoded(text.as_bytes()), unsigned, "{text}");
        assert_eq!(i64_encoded(text.as_bytes()), signed, "{text}");
    }
}

#[test]
fn doubles_are_read_as_in_c() {
    for (text, value, used) in [
        ("@D/wAAAAAAAA", 1.0, 12),
        ("%3FF8000000000000", 1.5, 17),
        ("#K", 10.0, 2),
        ("-0x10", -16.0, 5),
        ("1.5e2x", 150.0, 5),
        ("2e", 2.0, 1),
        ("--5", 5.0, 3),
        ("inf", f64::INFINITY, 3),
        ("-inf", f64::NEG_INFINITY, 4),
        ("abc", 0.0, 0),
        ("NAN", 0.0, 0),
    ] {
        let (got, got_used) = f64_prefix(text.as_bytes());
        assert_eq!((got.to_bits(), got_used), (value.to_bits(), used), "{text}");
    }
    assert!(f64_prefix(b"nan").0.is_nan());
    assert_eq!(f64_prefix(b"null").1, 3);
}

#[test]
fn numbers_are_written_as_in_c() {
    let print = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut out = Vec::new();
        f(&mut out);
        String::from_utf8(out).unwrap()
    };
    for (value, text) in [
        (0.0, "0"),
        (-0.0, "0"),
        (1.5, "1.5"),
        (-1.0 / 3.0, "-0.3333333"),
        (0.000_000_05, "0"),
        (-0.000_000_01, "-0"),
        (99.999_999_99, "100"),
        (1e-7, "0.0000001"),
        (1e19, "1e+19"),
        (1.234_567_8e25, "1.2345678e+25"),
        (f64::NAN, "null"),
    ] {
        assert_eq!(
            print(&|o| push_f64(o, Encoding::Decimal, value)),
            text,
            "{value:e}"
        );
    }
    assert_eq!(
        print(&|o| push_f64(o, Encoding::Base64, 1.0)),
        "@D/wAAAAAAAA"
    );
    assert_eq!(
        print(&|o| push_f64(o, Encoding::Hex, 1.5)),
        "%3FF8000000000000"
    );
    assert_eq!(print(&|o| push_u64(o, Encoding::Base64, 0)), "#A");
    assert_eq!(print(&|o| push_u64(o, Encoding::Hex, 255)), "0xFF");
    assert_eq!(print(&|o| push_i64(o, Encoding::Base64, -64)), "-#BA");
    assert_eq!(
        print(&|o| push_i64(o, Encoding::Decimal, i64::MIN)),
        "-9223372036854775808"
    );
}
