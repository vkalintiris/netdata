//! Tests for `ChunkReader::open`'s container validation (length, magic,
//! version — checked in that order by the shared container helper) and
//! `read_summary`'s handling of summary-only files.
//!
//! Fixtures are written with the crate's own writer
//! (`write_summary_only`) and patched byte-wise, so each test isolates
//! one header field.
//!
//! Pins:
//!
//! - wrong magic → `Error::InvalidMagic`;
//! - input under the 12-byte header floor → `Error::FileTooShort(have, need)`;
//! - any version but the current one → `Error::UnsupportedVersion` carrying
//!   the file's value, even on an otherwise-valid file (no forward
//!   compatibility);
//! - a summary-only file — the format's minimal valid shape — serves
//!   `read_summary` but is refused by `IndexReader::open`.
//!
//! - `decompress` returns what `zstd::decode_all` returns, frames with and
//!   without a declared size, concatenated frames, outputs larger than
//!   any first reservation, and fails where it fails: no input, a frame
//!   cut short, bytes after the last frame that are not a frame.
//!
//! Not pinned here: chunk addressing, per-chunk decode, CRC-on-access and
//! full writer↔reader round-trips (`src/tests/round_trip.rs`), and the
//! same header checks one layer down on the container itself
//! (chunk-file's own `container.rs` tests).
use super::*;

#[test]
fn error_on_bad_magic() {
    // A 32-byte blob — past the 12-byte header floor, so only the magic
    // check can fire — with a non-SFST magic is rejected at open with
    // `Error::InvalidMagic` (the container's BadMagic, reshaped).
    let data = b"BADXxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
    assert!(matches!(ChunkReader::open(data), Err(Error::InvalidMagic)));
}

#[test]
fn error_on_short_file() {
    // Four bytes — a well-formed magic, but under the 12-byte header —
    // fail on length alone, before the magic is even consulted: the
    // error pairs (actual len, header floor) = (4, 12).
    let data = b"SFST";
    assert!(matches!(
        ChunkReader::open(data),
        Err(Error::FileTooShort(4, 12))
    ));
}

#[test]
fn error_on_other_format_version() {
    // A valid file whose version field is patched to any other version is
    // rejected on open, the error carrying the file's value — readers
    // accept exactly the current version.
    let summary = crate::Summary {
        min_timestamp_s: 0,
        max_timestamp_s: 0,
        record_count: 1,
        content_meta: Vec::new(),
    };
    let mut buf = crate::writer::write_summary_only(std::io::Cursor::new(Vec::new()), &summary)
        .unwrap()
        .into_inner();
    // Header layout: magic(4) | version(4, LE) | num_chunks(4).
    buf[4..8].copy_from_slice(&2u32.to_le_bytes());
    assert!(matches!(
        ChunkReader::open(&buf),
        Err(Error::UnsupportedVersion(2))
    ));
}

#[test]
fn read_summary_serves_summary_only_files() {
    // A summary-only file (only the SUMR chunk) is the format's minimal
    // valid shape. `IndexReader::open` refuses it — open also eagerly
    // decodes META and PRIM, which don't exist here — while `read_summary`
    // touches header + TOC + SUMR only and must succeed, returning the
    // summary exactly as written.
    let summary = Summary {
        min_timestamp_s: 10,
        max_timestamp_s: 20,
        record_count: 3,
        content_meta: vec![1, 2, 3],
    };
    let buf = crate::writer::write_summary_only(std::io::Cursor::new(Vec::new()), &summary)
        .unwrap()
        .into_inner();
    assert!(crate::IndexReader::open(&buf).is_err());
    assert_eq!(crate::read_summary(&buf).unwrap(), summary);
}

#[test]
fn decompress_matches_decode_all() {
    // Bytes that compress well but not to nothing.
    let mut payload = Vec::new();
    for i in 0u32..300_000 {
        payload.extend_from_slice(&(i / 7).to_le_bytes());
    }
    let unsized_frame = zstd::encode_all(&payload[..], 3).unwrap();
    let sized_frame = zstd::bulk::compress(&payload, 3).unwrap();
    let small = zstd::bulk::compress(b"a few bytes", 3).unwrap();
    let mut concatenated = sized_frame.clone();
    concatenated.extend_from_slice(&small);
    concatenated.extend_from_slice(&unsized_frame);

    let cases: [(&str, &[u8], Option<usize>); 6] = [
        ("frame without a size", &unsized_frame, None),
        ("frame with its size", &sized_frame, None),
        ("concatenated frames", &concatenated, None),
        ("hint too small", &unsized_frame, Some(1)),
        ("hint too large", &unsized_frame, Some(payload.len() * 3)),
        ("small frame", &small, None),
    ];
    for (case, data, hint) in cases {
        let expected = zstd::decode_all(data).unwrap();
        assert_eq!(decompress(data, hint).unwrap(), expected, "{case}");
    }

    let mut trailing = small.clone();
    trailing.extend_from_slice(b"not a frame");
    let failing: [(&str, &[u8]); 3] = [
        ("no input", &[]),
        (
            "frame cut short",
            &unsized_frame[..unsized_frame.len() - 10],
        ),
        ("bytes after the last frame", &trailing),
    ];
    for (case, data) in failing {
        assert!(zstd::decode_all(data).is_err(), "{case}: decode_all fails");
        assert!(
            matches!(decompress(data, None), Err(Error::Zstd(_))),
            "{case}"
        );
    }
}
