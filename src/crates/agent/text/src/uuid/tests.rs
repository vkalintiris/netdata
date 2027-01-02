// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected values were printed by the C build.

use super::*;

#[test]
fn uuids_are_read_and_written_as_c_does() {
    let lower = "550e8400-e29b-41d4-a716-446655440000";
    let uuid = parse(lower).unwrap();
    assert_eq!(unparse_lower(&uuid), lower);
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
fn the_same_content_gives_the_uuid_of_c() {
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

/// The values are those of `XXH3_64bits()` of the C library.
#[test]
fn the_token_of_the_services_is_that_of_c() {
    for (id, token) in [
        (
            "00000000000000000000000000000000",
            15_034_821_391_391_295_848,
        ),
        (
            "0123456789abcdef0123456789abcdef",
            2_806_489_347_123_921_551,
        ),
        (
            "01234567-89AB-CDEF-0123-456789abcdef",
            2_806_489_347_123_921_551,
        ),
        (
            "fffefdfc-fbfa-f9f8-8040-201008040201",
            5_531_136_924_804_939_837,
        ),
    ] {
        assert_eq!(service_token(id), Some(token), "{id}");
    }
    for bad in ["", "0123", &"g".repeat(32), &"-".repeat(36)] {
        assert_eq!(service_token(bad), None, "{bad}");
    }
}
