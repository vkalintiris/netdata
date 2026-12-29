// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected values were printed by the C build.

use super::*;

#[test]
fn text_forms() {
    let lower = "550e8400-e29b-41d4-a716-446655440000";
    let uuid = parse(lower).unwrap();
    assert_eq!(unparse_lower(&uuid), lower);
    assert_eq!(unparse_upper(&uuid), "550E8400-E29B-41D4-A716-446655440000");
    assert_eq!(
        unparse_lower_compact(&uuid),
        "550e8400e29b41d4a716446655440000"
    );
    assert_eq!(
        parse_compact("550E8400E29B41D4A716446655440000"),
        Some(uuid)
    );
    assert_eq!(parse_compact(lower), None);
    assert_eq!(parse(format!("{lower}-tail")), Some(uuid));
    assert_eq!(parse("550e-8400e29b41d4a716446655440000"), None);
    assert_eq!(parse("550e8400-e29b41d4a716446655440000"), None);
    assert_eq!(parse(""), None);
    assert!(is_null(&ZERO) && !is_null(&uuid));
}

#[test]
fn derived_from_content() {
    assert_eq!(
        unparse_lower(&from_hash(lower_bytes())),
        "95fb7f18-60ff-46a6-86d4-257f1e3ae47f"
    );
    assert_eq!(
        unparse_lower(&from_hash(b"")),
        "7f498d46-24c3-4160-9898-4701d306aa99"
    );
}

fn lower_bytes() -> &'static [u8] {
    b"550e8400-e29b-41d4-a716-446655440000"
}
