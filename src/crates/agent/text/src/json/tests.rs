// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected documents are those of `buffer_unittest()` and of the same calls made to the C build.

use super::*;

fn done(wb: JsonWriter) -> String {
    String::from_utf8(wb.finalize()).unwrap()
}

#[test]
fn layout() {
    assert_eq!(done(JsonWriter::new(JsonOptions::default())), "{\n}\n");

    let mut wb = JsonWriter::new(JsonOptions::default());
    wb.member_add_string("hello", "world");
    wb.member_add_string("alpha", "this: \" is a double quote");
    wb.member_add_object("object1");
    wb.member_add_string("hello", "world");
    assert_eq!(
        done(wb),
        "{\n    \"hello\":\"world\",\n    \"alpha\":\"this: \\\" is a double quote\",\n    \
         \"object1\":{\n        \"hello\":\"world\"\n    }\n}\n"
    );
}

#[test]
fn arrays() {
    let mut wb = JsonWriter::new(JsonOptions::default());
    wb.member_add_array("a");
    wb.add_array_item_int64(-1);
    wb.add_array_item_array();
    wb.add_array_item_double(0.5);
    wb.add_array_item_double(f64::NAN);
    wb.array_close();
    wb.add_array_item_object();
    wb.member_add_boolean("b", false);
    wb.object_close();
    wb.add_array_item_time_ms(5);
    assert_eq!(
        done(wb),
        "{\n    \"a\":[-1,\n        [0.5,null],{\n            \"b\":false\n        },5000]\n}\n"
    );

    let options = JsonOptions {
        minify: true,
        newline_on_array_items: true,
    };
    let mut wb = JsonWriter::new(options);
    wb.member_add_array("a");
    wb.add_array_item_uint64(1);
    assert_eq!(done(wb), "{\"a\":[1\n    ]}");
}

#[test]
fn fragments_close_only_what_they_opened() {
    let mut wb = JsonWriter::with(Vec::new(), "\"", "\"", 0, false, JsonOptions::MINIFY);
    wb.member_add_anonymous_array();
    wb.add_array_item_uint64(1);
    assert_eq!(done(wb), "[1]");

    for depth in 1..=2 {
        for anonymous in [false, true] {
            let mut wb = JsonWriter::with(
                Vec::new(),
                "\"",
                "\"",
                depth,
                anonymous,
                JsonOptions::MINIFY,
            );
            wb.member_add_object("o");
            wb.member_add_array("a");
            wb.add_array_item_uint64(1);
            assert_eq!(
                done(wb),
                if anonymous {
                    "{\"o\":{\"a\":[1]}}"
                } else {
                    "\"o\":{\"a\":[1]}"
                }
            );
        }
    }
}

#[test]
fn values() {
    let mut wb = JsonWriter::with(b"x=".to_vec(), "'", "'", 0, true, JsonOptions::MINIFY);
    wb.member_add_string("k\x01\x08\x1f/", b"\t\r\n\x0c\\\xff\0cut");
    wb.member_add_string_opt("n", None::<&str>);
    wb.member_add_string_or_omit("gone", Some(""));
    wb.member_add_string_or_empty("e", None::<&str>);
    wb.member_add_uuid("z", Some(&uuid::ZERO));
    wb.member_add_uuid_compact("u", Some(&[0xab; 16]));
    wb.member_add_time_t_formatted("t0", 0, true);
    wb.member_add_time_t_formatted("rel", -600, true);
    wb.member_add_time_t_formatted("abs", 1_714_979_289, true);
    wb.member_add_datetime_rfc3339("d", 1_714_979_289_123_456, true);
    wb.member_add_duration_ut("dur", 3_599_999);
    wb.member_add_key_only("raw");
    wb.raw("[]");
    let out = wb.finalize();
    let expected: &[u8] =
        b"x={'k\\u0001\\b\\u001F/':'\\t\\r\\n\\f\\\\\xff','n':null,'e':'','z':null,\
        'u':'abababababababababababababababab','t0':null,'rel':-600,'abs':'2024-05-06T07:08:09Z',\
        'd':'2024-05-06T07:08:09.12Z','dur':'3s 599ms 999us','raw':[]}";
    assert_eq!(out, expected);
}

#[test]
fn table_field() {
    use crate::fields::*;

    let mut wb = JsonWriter::new(JsonOptions::MINIFY);
    table_begin(&mut wb, Some("h"), 1, "help");
    wb.member_add_object("columns");
    let field = Field {
        key: "k",
        name: "n",
        max: Some(f64::NAN),
        sort: FieldSort {
            descending: true,
            fixed: true,
        },
        ..Field::default()
    };
    add_field(&mut wb, 0, &field);
    wb.object_close();
    assert_eq!(
        String::from_utf8(finalize_with_expiry(wb, 5)).unwrap(),
        "{\"hostname\":\"h\",\"status\":200,\"type\":\"table\",\"update_every\":1,\"has_history\":false,\
         \"help\":\"help\",\"columns\":{\"k\":{\"index\":0,\"unique_key\":false,\"name\":\"n\",\"visible\":false,\
         \"type\":\"none\",\"visualization\":\"value\",\"value_options\":{\"transform\":\"none\",\
         \"decimal_points\":0,\"default_value\":null},\"sort\":\"ascending\",\"sortable\":false,\"sticky\":false,\
         \"summary\":\"uniqueCount\",\"filter\":\"none\",\"full_width\":false,\"wrap\":false,\
         \"default_expanded_filter\":false}},\"expires\":5}"
    );
}

#[test]
fn strings_are_escaped_byte_for_byte() {
    let escaped = |text: &[u8]| {
        let mut out = Vec::new();
        escape_into(&mut out, text);
        out
    };
    // each byte on its own, between others, and next to another that needs something
    for c in 1..=255u8 {
        let alone: Vec<u8> = match c {
            b'\n' => b"\\n".to_vec(),
            b'\r' => b"\\r".to_vec(),
            b'\t' => b"\\t".to_vec(),
            0x08 => b"\\b".to_vec(),
            0x0c => b"\\f".to_vec(),
            b'"' | b'\\' => vec![b'\\', c],
            0..0x20 => format!("\\u00{c:02X}").into_bytes(),
            _ => vec![c],
        };
        assert_eq!(
            escaped(&[b'a', c, c, b'b']),
            [b"a", &alone[..], &alone, b"b"].concat()
        );
    }
    // and at every place of a text that is looked at in blocks
    for at in 0..24 {
        let mut text = vec![b'a'; 24];
        text.insert(at, b'"');
        let mut expected = vec![b'a'; 24];
        expected.splice(at..at, *b"\\\"");
        assert_eq!(escaped(&text), expected, "{at}");
    }
    assert_eq!(escaped(b""), b"");
    // a NUL ends the text
    assert_eq!(escaped(b"a\"\0b\""), b"a\\\"");
}
