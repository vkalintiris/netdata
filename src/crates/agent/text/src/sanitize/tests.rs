// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected strings were printed by the sanitizers of the C build.

use super::*;

#[test]
fn tables() {
    assert_eq!(label_name("  my label=name:x ", 200), b"my_label_name_x");
    assert_eq!(label_value("a;b=c,  d\\e\x01", 200), b"a:b:c. d/e");
    assert_eq!(label_value("", 200), b"[none]");
    assert_eq!(label_value("", 4), b"[no");
    assert_eq!(label_value("___", 200), b"[none]");
    assert_eq!(prometheus_label_name("a.b-c:é", 200), b"a_b_c:_");
    assert_eq!(function_name("fn \"x\" é", 200), "fn 'x' é".as_bytes());
    assert_eq!(external_plugins("a!b'c=d|e\\f", 200), b"a_b_c_d_e/f");
    assert_eq!(chart_name("!cpu 0+1 é", 200), "_cpu_0_1_é".as_bytes());
    assert_eq!(fix_chart_name("!a b"), b"_a_b");
    assert_eq!(variable_name("a-b c"), (b"a-b_c".to_vec(), true));
    assert_eq!(variable_name("abc"), (b"abc".to_vec(), false));
    let long = format!(" {}", "a".repeat(1100));
    assert_eq!(variable_name(long), ("a".repeat(1024).into_bytes(), true));
}

#[test]
fn utf8() {
    let r = text_sanitize(b"a\"b\\c\xff\xc3 d\xc3\xa9", 200, &RRD_STRING, true, "em");
    assert_eq!(
        (r.text.as_slice(), r.characters),
        ("a'b/cffc3 dé".as_bytes(), 10)
    );
    let r = text_sanitize("aaaé€", 6, &RRD_STRING, true, "em");
    assert_eq!((r.text.as_slice(), r.characters), ("aaaé".as_bytes(), 4));
}

#[test]
fn escapes() {
    assert_eq!(
        json_string(b"a\"\\\x01\x1f\xc3\xa9", 100),
        b"a\\\"\\\\_\x1f__"
    );
    assert_eq!(json_escape_string("a\"b\"c", 5), b"a\\\"b");
    assert_eq!(command_argument("--a'b$\n", 100).unwrap(), b"a'\\''b__");
    assert_eq!(command_argument("a'bc", 5), None);
    let mut out = Vec::new();
    html_escape_into(&mut out, "<a href='/'>&\"");
    assert_eq!(out, b"&lt;a href=&#x27;&#x2F;&#x27;&gt;&amp;&quot;");
    assert!(
        is_api_valid_character(b'a')
            && !is_api_valid_character(b' ')
            && !is_api_valid_character(b'$')
    );
}
