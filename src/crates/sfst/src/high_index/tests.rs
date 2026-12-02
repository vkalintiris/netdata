//! Tests for framed high-card dictionaries and their block index.
//!
//! Pins:
//!
//! - a framed payload decodes, whole, to exactly the bincode of the field
//!   (what every existing reader sees), and a field too small to frame
//!   packs exactly as before, with no index;
//! - the three block primitives (find a key, the key at an ordinal, every
//!   key in order) agree with the whole dictionary on generated
//!   dictionaries: one block, exactly two blocks, a key longer than a
//!   block, empty values, keys sharing long prefixes; probing the first and
//!   last key of every block and absent keys below, between and above;
//! - every validation of the index and of a decoded block returns
//!   `CorruptIndex`, as does an `HX{i}` without its `HF{i}`;
//! - files written through the writers carry `HX{i}` right after a large
//!   `HF{i}`, and the declared index count is enforced.

use std::io::Cursor;
use std::ops::ControlFlow;

use bumpalo::Bump;

use super::*;
use crate::reader::{ChunkReader, decode_high_field, decode_high_field_keys};
use crate::{IndexWriter, RowIndex, ZSTD_LEVEL_DEFAULT};

/// The field of sorted `keys`, mask of key `i` = `i % 256`.
fn field(keys: &[Vec<u8>]) -> HighField {
    let mut sorted = keys.to_vec();
    sorted.sort();
    sorted.dedup();
    let strings: Vec<String> = sorted
        .iter()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    let masks = (0..strings.len()).map(|i| i as u8).collect();
    HighField::for_write(&strings, masks)
}

/// The field as a reader loads it (offsets built).
fn loaded(f: &HighField) -> HighField {
    decode_high_field(&crate::writer::pack(f, ZSTD_LEVEL_DEFAULT).unwrap()).unwrap()
}

fn framed(f: &HighField, limit: usize) -> (Vec<u8>, HighFieldIndex) {
    frame_high_field(f, ZSTD_LEVEL_DEFAULT, limit).unwrap()
}

fn open<'a>(payload: &'a [u8], index: &HighFieldIndex) -> Result<FramedDict<'a>, Error> {
    FramedDict::open(
        payload,
        &crate::writer::pack(index, ZSTD_LEVEL_DEFAULT).unwrap(),
    )
}

/// Generated dictionaries, each with the block size that frames it.
fn cases() -> Vec<(&'static str, HighField, usize)> {
    let plain: Vec<Vec<u8>> = (0..500)
        .map(|i| format!("f=v{i:05}").into_bytes())
        .collect();
    let long_prefix: Vec<Vec<u8>> = (0..300)
        .map(|i| format!("f={}{i:04}", "p".repeat(200)).into_bytes())
        .collect();
    let mut with_long: Vec<Vec<u8>> = (0..40).map(|i| format!("f=a{i:03}").into_bytes()).collect();
    with_long.push(format!("f=m{}", "x".repeat(5_000)).into_bytes());
    with_long.extend((0..40).map(|i| format!("f=z{i:03}").into_bytes()));
    let mut empties: Vec<Vec<u8>> = vec![b"f=".to_vec()];
    empties.extend((0..100).map(|i| format!("f={i:03}").into_bytes()));
    // Varied lengths, so key lengths take 1, 3 and 5 varint bytes.
    let varied: Vec<Vec<u8>> = (0..60)
        .map(|i| format!("f={i:03}{}", "y".repeat([1, 300, 70_000][i % 3])).into_bytes())
        .collect();
    vec![
        ("one block", field(&plain), usize::MAX),
        ("exactly two blocks", field(&plain), 500 * 8 / 2),
        ("many blocks", field(&plain), 64),
        ("a key per block", field(&plain), 1),
        ("long shared prefixes", field(&long_prefix), 2_000),
        ("a key longer than a block", field(&with_long), 100),
        ("empty values", field(&empties), 50),
        ("varint widths", field(&varied), 1_000),
    ]
}

#[test]
fn framed_payloads_decode_whole_to_the_same_bytes() {
    for (name, f, limit) in cases() {
        let (payload, index) = framed(&f, limit);
        let serialized = bincode::serde::encode_to_vec(&f, bincode::config::standard()).unwrap();
        assert_eq!(
            zstd::decode_all(&payload[..]).unwrap(),
            serialized,
            "{name}: the stream decoder sees the bincode of the field"
        );
        assert_eq!(decode_high_field(&payload).unwrap(), f, "{name}");
        let blocks = index.first_ordinals.len();
        assert_eq!(
            index.keys_frames.len() + index.lens_frames.len() + index.masks_frames.len(),
            3 * (blocks + 1),
            "{name}"
        );
        if name == "exactly two blocks" {
            assert_eq!(blocks, 2);
        }
        if name == "one block" {
            assert_eq!(blocks, 1);
        }
    }
}

// The keys read in place from a decoded payload, framed or not, and block
// by block from a framed one, are the field's: the same key bytes, lengths
// and masks.
#[test]
fn keys_read_in_place_are_the_fields_keys() {
    for (name, f, limit) in cases() {
        let plain = crate::writer::pack(&f, ZSTD_LEVEL_DEFAULT).unwrap();
        let (payload, index) = framed(&f, limit);
        for (layout, payload) in [("plain", &plain), ("framed", &payload)] {
            let keys = decode_high_field_keys(payload).unwrap();
            let mut offsets = vec![0u32];
            for &len in f.key_lens() {
                offsets.push(offsets.last().unwrap() + len);
            }
            assert_eq!(
                (keys.keys_blob(), keys.offsets(), keys.masks()),
                (f.keys_blob(), &offsets[..], &f.masks[..]),
                "{name}, {layout}"
            );
        }
        // Block by block, a framed field gives the same keys and masks.
        let dict = open(&payload, &index).unwrap();
        let (mut blob, mut masks, mut ordinals) = (Vec::new(), Vec::new(), Vec::new());
        dict.for_each_block(|first, keys, offsets, block_masks| {
            ordinals.push(first);
            assert_eq!(offsets.len(), block_masks.len() + 1, "{name}");
            assert_eq!(offsets[block_masks.len()] as usize, keys.len(), "{name}");
            blob.extend_from_slice(keys);
            masks.extend_from_slice(block_masks);
        })
        .unwrap();
        assert_eq!(
            (&blob[..], &masks[..]),
            (f.keys_blob(), &f.masks[..]),
            "{name}"
        );
        assert_eq!(ordinals, index.first_ordinals, "{name}");
    }
}

// A payload whose sections disagree is corrupt, never a panic.
#[test]
fn keys_of_a_payload_that_disagrees_with_itself_are_corrupt() {
    let pack = |bytes: &[u8]| zstd::encode_all(bytes, ZSTD_LEVEL_DEFAULT).unwrap();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("keys longer than the payload", vec![9, b'f', b'=']),
        (
            "lengths summing past the keys",
            vec![3, b'f', b'=', b'a', 1, 4, 1, 0],
        ),
        ("a mask short", vec![3, b'f', b'=', b'a', 1, 3, 0]),
        ("a length cut short", vec![3, b'f', b'=', b'a', 1, 251, 3]),
    ];
    for (name, bytes) in cases {
        assert!(
            matches!(
                decode_high_field_keys(&pack(&bytes)),
                Err(Error::CorruptIndex(_))
            ),
            "{name}"
        );
    }
}

#[test]
fn small_fields_pack_as_before_without_an_index() {
    let f = field(&[b"f=a".to_vec(), b"f=b".to_vec()]);
    let (payload, index) = pack_high_field(&f, ZSTD_LEVEL_DEFAULT).unwrap();
    assert!(index.is_none());
    assert_eq!(
        payload,
        crate::writer::pack(&f, ZSTD_LEVEL_DEFAULT).unwrap()
    );
    // One key is never framed, however long.
    let one = field(&[format!("f={}", "x".repeat(2 * BLOCK_KEY_BYTES)).into_bytes()]);
    assert!(
        pack_high_field(&one, ZSTD_LEVEL_DEFAULT)
            .unwrap()
            .1
            .is_none()
    );
    // Two keys past one block are.
    let two = field(&[
        b"f=a".to_vec(),
        format!("f=b{}", "x".repeat(BLOCK_KEY_BYTES)).into_bytes(),
    ]);
    let (payload, index) = pack_high_field(&two, ZSTD_LEVEL_DEFAULT).unwrap();
    let dict = FramedDict::open(&payload[..], &index.unwrap()).unwrap();
    assert_eq!(dict.num_blocks(), 2);
}

#[test]
fn block_primitives_agree_with_the_whole_dictionary() {
    for (name, f, limit) in cases() {
        let whole = loaded(&f);
        let (payload, index) = framed(&f, limit);
        let dict = open(&payload, &index).unwrap();
        assert_eq!(dict.len(), whole.len(), "{name}");
        let mut dec = BlockDecoder::new().unwrap();
        let mut block = DictBlock::default();

        // Every key in order, one block at a time.
        let mut seen = Vec::new();
        dict.for_each(|ord, key, mask| {
            seen.push((ord, key.to_vec(), mask));
            ControlFlow::Continue(())
        })
        .unwrap();
        let want: Vec<(u32, Vec<u8>, u8)> = (0..whole.len())
            .map(|i| (i as u32, whole.key(i).to_vec(), whole.masks[i]))
            .collect();
        assert_eq!(seen, want, "{name}: for_each");

        // Every key found and every ordinal resolved, the first and last of
        // each block among them.
        // The lookup by ordinal comes first: it leaves the block without
        // its masks, which `find` must then decode.
        for i in 0..whole.len() {
            let ord = i as u32;
            let key = dict.key_at(ord, &mut dec, &mut block).unwrap().unwrap();
            assert_eq!(key, whole.key(i), "{name}: key {i}");
            assert_eq!(
                dict.find(whole.key(i), &mut dec, &mut block).unwrap(),
                Some((ord, whole.masks[i])),
                "{name}: find key {i}"
            );
        }
        for (b, &first) in index.first_ordinals.iter().enumerate() {
            assert_eq!(
                dict.block_of(first),
                Some(b),
                "{name}: first key of block {b}"
            );
            if b > 0 {
                assert_eq!(
                    dict.block_of(first - 1),
                    Some(b - 1),
                    "{name}: last key of block {}",
                    b - 1
                );
            }
        }
        assert_eq!(
            dict.key_at(whole.len() as u32, &mut dec, &mut block)
                .unwrap(),
            None
        );
        assert_eq!(dict.key_at(u32::MAX, &mut dec, &mut block).unwrap(), None);

        // Absent keys: below the first, between neighbours, above the last.
        let mut absent: Vec<Vec<u8>> =
            vec![Vec::new(), b"a".to_vec(), b"f".to_vec(), b"z".to_vec()];
        absent.push([whole.key(whole.len() - 1), b"\xff"].concat());
        for i in 0..whole.len() {
            let mut between = whole.key(i).to_vec();
            between.push(0);
            if i + 1 == whole.len() || between.as_slice() < whole.key(i + 1) {
                absent.push(between);
            }
        }
        for key in &absent {
            assert_eq!(
                dict.find(key, &mut dec, &mut block).unwrap(),
                None,
                "{name}: {:?} is absent",
                String::from_utf8_lossy(key)
            );
        }

        // Stopping early visits nothing more.
        let mut visits = 0;
        dict.for_each(|_, _, _| {
            visits += 1;
            ControlFlow::Break(())
        })
        .unwrap();
        assert_eq!(visits, 1);
    }
}

#[test]
fn separators_are_the_shortest_exact_prefixes() {
    let f = field(&[
        b"f=abcdef".to_vec(),
        b"f=abcxyz".to_vec(),
        b"f=abd".to_vec(),
        b"f=b".to_vec(),
    ]);
    let (_, index) = framed(&f, 1);
    assert_eq!(index.separator_lens, vec![0, 6, 5, 3]);
    assert_eq!(index.separators, b"f=abcxf=abdf=b".to_vec());
}

/// The payload and index of a dictionary of three blocks.
fn three_blocks() -> (HighField, Vec<u8>, HighFieldIndex) {
    let keys: Vec<Vec<u8>> = (0..30).map(|i| format!("f=v{i:03}").into_bytes()).collect();
    let f = field(&keys);
    let (payload, index) = framed(&f, 60);
    assert_eq!(index.first_ordinals, vec![0, 10, 20]);
    (f, payload, index)
}

fn assert_corrupt(result: Result<impl Sized, Error>, what: &str) {
    match result {
        Err(Error::CorruptIndex(_)) => {}
        Err(e) => panic!("{what}: expected CorruptIndex, got {e}"),
        Ok(_) => panic!("{what}: expected CorruptIndex, got Ok"),
    }
}

/// Every block decoded and every key looked up through `dict`.
fn read_all(dict: &FramedDict<'_>) -> Result<(), Error> {
    dict.for_each(|_, _, _| ControlFlow::Continue(()))?;
    let mut dec = BlockDecoder::new()?;
    let mut block = DictBlock::default();
    for ord in 0..dict.len() as u32 {
        dict.key_at(ord, &mut dec, &mut block)?;
    }
    Ok(())
}

#[test]
fn an_index_that_disagrees_with_its_payload_is_corrupt() {
    let (_, payload, index) = three_blocks();
    let edit = |change: &dyn Fn(&mut HighFieldIndex)| {
        let mut bad = index.clone();
        change(&mut bad);
        bad
    };

    let cases: Vec<(&str, HighFieldIndex)> = vec![
        (
            "no blocks",
            edit(&|i| {
                i.first_ordinals.clear();
                i.separator_lens.clear();
            }),
        ),
        (
            "a short array",
            edit(&|i| {
                i.lens_frames.pop();
            }),
        ),
        (
            "ordinals not starting at 0",
            edit(&|i| i.first_ordinals[0] = 1),
        ),
        (
            "ordinals not increasing",
            edit(&|i| i.first_ordinals[2] = 10),
        ),
        ("an ordinal past the keys", edit(&|i| i.key_count = 20)),
        ("key bytes decreasing", edit(&|i| i.key_byte_starts[2] = 0)),
        (
            "frame offsets decreasing",
            edit(&|i| i.keys_frames.swap(1, 2)),
        ),
        (
            "a section before the previous",
            edit(&|i| i.lens_frames[0] = 0),
        ),
        (
            "frames past the payload",
            edit(&|i| {
                *i.masks_frames.last_mut().unwrap() += 1;
            }),
        ),
        (
            "frames short of the payload",
            edit(&|i| {
                *i.masks_frames.last_mut().unwrap() -= 1;
            }),
        ),
        (
            "separator lengths past their bytes",
            edit(&|i| i.separator_lens[1] += 100),
        ),
        (
            "a first-block separator",
            edit(&|i| {
                i.separator_lens[0] = 1;
                i.separators.insert(0, b'f');
            }),
        ),
        (
            "separators not increasing",
            edit(&|i| {
                let (a, b) = (i.separator_lens[1] as usize, i.separator_lens[2] as usize);
                assert_eq!(a, b);
                let (first, second) = i.separators.split_at_mut(a);
                first.swap_with_slice(&mut second[..b]);
            }),
        ),
    ];
    for (what, bad) in cases {
        assert_corrupt(open(&payload, &bad).and_then(|d| read_all(&d)), what);
    }

    // Opens, but a decoded block disagrees with it.
    let decode_cases: Vec<(&str, HighFieldIndex)> = vec![
        (
            "an ordinal off the decoded key count",
            edit(&|i| i.first_ordinals[1] = 9),
        ),
        (
            "key bytes off the decoded keys",
            edit(&|i| i.key_byte_starts[1] += 1),
        ),
        (
            "a frame offset inside a frame",
            edit(&|i| i.keys_frames[1] += 1),
        ),
        (
            "a separator above the block's first key",
            edit(&|i| {
                let last = i.separators.len() - 1;
                i.separators[last] += 1;
            }),
        ),
    ];
    for (what, bad) in decode_cases {
        let dict = open(&payload, &bad).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_corrupt(read_all(&dict), what);
    }
}

/// `plain` as one zstd frame with its content checksum, as the writer
/// frames.
fn checksummed(plain: &[u8]) -> Vec<u8> {
    let mut c = zstd::bulk::Compressor::new(ZSTD_LEVEL_DEFAULT).unwrap();
    c.include_checksum(true).unwrap();
    c.compress(plain).unwrap()
}

/// `payload` with block `b`'s frame among `frames` replaced by `plain`,
/// compressed, and `index` shifted to match.
fn replace_frame(
    payload: &[u8],
    index: &mut HighFieldIndex,
    section: usize,
    b: usize,
    plain: &[u8],
) -> Vec<u8> {
    let frames = match section {
        0 => &index.keys_frames,
        1 => &index.lens_frames,
        _ => &index.masks_frames,
    };
    let (start, end) = (frames[b] as usize, frames[b + 1] as usize);
    let frame = checksummed(plain);
    let delta = frame.len() as i64 - (end - start) as i64;
    let out = [&payload[..start], &frame[..], &payload[end..]].concat();
    for offsets in [
        &mut index.keys_frames,
        &mut index.lens_frames,
        &mut index.masks_frames,
    ] {
        for o in offsets.iter_mut() {
            if *o as usize >= end {
                *o = (*o as i64 + delta) as u64;
            }
        }
    }
    out
}

#[test]
fn a_block_that_disagrees_with_itself_is_corrupt() {
    let (_, payload, index) = three_blocks();
    // Block 1 holds 10 keys of 6 bytes.
    let cases: Vec<(&str, usize, Vec<u8>)> = vec![
        (
            "key lengths not summing to the key bytes",
            1,
            [vec![7u8], vec![6; 9]].concat(),
        ),
        ("fewer key lengths than keys", 1, vec![6; 9]),
        ("a truncated varint", 1, [vec![6u8; 9], vec![251]].concat()),
        (
            "a varint too wide for a length",
            1,
            [vec![6u8; 9], vec![253]].concat(),
        ),
        ("fewer masks than keys", 2, vec![0; 9]),
        (
            "keys out of their separators",
            0,
            b"f=v009f=v011f=v012f=v013f=v014f=v015f=v016f=v017f=v018f=v019".to_vec(),
        ),
    ];
    for (what, section, plain) in cases {
        let mut bad = index.clone();
        let bad_payload = replace_frame(&payload, &mut bad, section, 1, &plain);
        let dict = open(&bad_payload, &bad).unwrap_or_else(|e| panic!("{what}: {e}"));
        let mut dec = BlockDecoder::new().unwrap();
        let mut block = DictBlock::default();
        assert_corrupt(dict.decode_block(1, &mut dec, &mut block), what);
        // The other blocks still read.
        dict.decode_block(0, &mut dec, &mut block).unwrap();
        dict.decode_block(2, &mut dec, &mut block).unwrap();
    }
    // The block's own keys, in a frame without its checksum.
    let (f, _, _) = three_blocks();
    let whole = loaded(&f);
    let keys: Vec<u8> = (10..20).flat_map(|i| whole.key(i).to_vec()).collect();
    let mut bad = index.clone();
    let start = bad.keys_frames[1] as usize;
    let end = bad.keys_frames[2] as usize;
    let frame = zstd::bulk::compress(&keys, ZSTD_LEVEL_DEFAULT).unwrap();
    let delta = frame.len() as i64 - (end - start) as i64;
    let bad_payload = [&payload[..start], &frame[..], &payload[end..]].concat();
    for offsets in [
        &mut bad.keys_frames,
        &mut bad.lens_frames,
        &mut bad.masks_frames,
    ] {
        for o in offsets.iter_mut() {
            if *o as usize >= end {
                *o = (*o as i64 + delta) as u64;
            }
        }
    }
    let dict = open(&bad_payload, &bad).unwrap();
    let mut dec = BlockDecoder::new().unwrap();
    assert_corrupt(
        dict.decode_block(1, &mut dec, &mut DictBlock::default()),
        "a frame without its checksum",
    );
    dict.decode_block(0, &mut dec, &mut DictBlock::default())
        .unwrap();

    // A frame that is not zstd at all.
    let start = index.keys_frames[1] as usize;
    let mut bad_payload = payload.clone();
    bad_payload[start..start + 4].copy_from_slice(b"junk");
    let dict = open(&bad_payload, &index).unwrap();
    let mut dec = BlockDecoder::new().unwrap();
    assert_corrupt(
        dict.decode_block(1, &mut dec, &mut DictBlock::default()),
        "junk",
    );
}

/// Block 1's frame of `section` (0 keys, 1 key lengths, 2 masks).
fn block_frame(index: &HighFieldIndex, section: usize) -> std::ops::Range<usize> {
    let frames = [&index.keys_frames, &index.lens_frames, &index.masks_frames][section];
    frames[1] as usize..frames[2] as usize
}

/// A flipped byte in one block's frame fails that block's decode (its
/// frame checksum) and nothing else: the other blocks' lookups never need
/// those bytes.
#[test]
fn a_flipped_frame_byte_fails_only_its_block() {
    let (f, payload, index) = three_blocks();
    let whole = loaded(&f);
    for section in 0..3 {
        let frame = block_frame(&index, section);
        // The last content byte, ahead of the 4-byte checksum.
        let mut bad = payload.clone();
        bad[frame.end - 5] ^= 0x01;
        let dict = open(&bad, &index).unwrap();
        let mut dec = BlockDecoder::new().unwrap();
        let mut block = DictBlock::default();
        assert_corrupt(
            dict.decode_block(1, &mut dec, &mut block),
            &format!("section {section}"),
        );
        assert_corrupt(
            dict.find(whole.key(15), &mut dec, &mut block),
            &format!("section {section}: find in block 1"),
        );
        for i in [0, 9, 20, 29] {
            assert_eq!(
                dict.find(whole.key(i), &mut dec, &mut block).unwrap(),
                Some((i as u32, whole.masks[i])),
                "section {section}: key {i}"
            );
            let key = dict
                .key_at(i as u32, &mut dec, &mut block)
                .unwrap()
                .unwrap();
            assert_eq!(key, whole.key(i));
        }
        // The whole-stream decode reads every frame, so it fails too.
        assert!(decode_high_field(&bad).is_err(), "section {section}");
    }
}

/// The same flips in a written file: the block path catches them when (and
/// only when) it decodes the block; the whole-dictionary path catches them
/// by the chunk's crc32; a flip in `HX{i}` is caught by its crc32.
#[test]
fn a_flipped_byte_in_a_file_is_caught_on_both_paths() {
    let bytes = file_with_big_field(2_000, 50);
    let reader = ChunkReader::open(&bytes).unwrap();
    let dict = reader.high_field_dict(0).unwrap().unwrap();
    assert_eq!(dict.num_blocks(), 2);
    let index = dict.index.clone();
    let whole = reader.high_field(0).unwrap();
    let container = chunk_file::container::Container::open(
        &bytes,
        b"SFST",
        u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
    )
    .unwrap();
    let hf_at = container.chunk_meta(*b"HF\0\0").unwrap().offset as usize;
    let hx_at = container.chunk_meta(*b"HX\0\0").unwrap().offset as usize;
    let crc_error = |e: Error| matches!(&e, Error::CorruptIndex(m) if m.contains("CRC"));
    let first_of_block_1 = index.first_ordinals[1] as usize;
    for section in 0..3 {
        let mut bad = bytes.clone();
        bad[hf_at + block_frame(&index, section).end - 5] ^= 0x01;
        let reader = ChunkReader::open(&bad).unwrap();
        assert!(
            reader.high_field(0).is_err_and(crc_error),
            "section {section}: the whole path checks the chunk crc32"
        );
        let dict = reader.high_field_dict(0).unwrap().unwrap();
        let mut dec = BlockDecoder::new().unwrap();
        let mut block = DictBlock::default();
        assert_eq!(
            dict.find(whole.key(5), &mut dec, &mut block).unwrap(),
            Some((5, whole.masks[5])),
            "section {section}: block 0 is intact"
        );
        assert_corrupt(
            dict.find(whole.key(first_of_block_1), &mut dec, &mut block),
            &format!("section {section}: block 1"),
        );
        // A key lookup by ordinal reads the keys and their lengths, not the
        // masks.
        let by_ordinal = dict.key_at(first_of_block_1 as u32, &mut dec, &mut block);
        if section == 2 {
            assert_eq!(by_ordinal.unwrap(), Some(whole.key(first_of_block_1)));
        } else {
            assert_corrupt(
                by_ordinal,
                &format!("section {section}: block 1 by ordinal"),
            );
        }
    }
    let mut bad = bytes.clone();
    bad[hx_at + 3] ^= 0x01;
    let reader = ChunkReader::open(&bad).unwrap();
    assert!(
        reader.high_field_dict(0).is_err_and(crc_error),
        "HX is read through its crc32"
    );
    assert_eq!(reader.high_field(0).unwrap(), whole);
}

/// A logs-shaped file of `n` rows, row `i` carrying `big=<value i>` (a
/// high-card field) and `level=info`.
fn file_with_big_field(n: usize, value_len: usize) -> Vec<u8> {
    let arena = Bump::new();
    let mut ri = RowIndex::new(&arena, 10);
    for i in 0..n {
        let big = ri.intern(None, &format!("big={i:06}{}", "x".repeat(value_len)));
        let level = ri.intern(None, "level=info");
        ri.row(1_000 + i as i64, &[big, level]);
    }
    let (buf, _, _) = IndexWriter::write_into(&ri, Cursor::new(Vec::new()), Vec::new()).unwrap();
    buf.into_inner()
}

#[test]
fn the_writer_frames_large_dictionaries_and_places_their_index_after_them() {
    // 2,000 keys of about 60 bytes: about 120 KiB, two blocks.
    let bytes = file_with_big_field(2_000, 50);
    let reader = ChunkReader::open(&bytes).unwrap();
    assert!(reader.has_high_field_index(0));
    let dict = reader.high_field_dict(0).unwrap().unwrap();
    assert_eq!(dict.num_blocks(), 2);
    assert_eq!(dict.len(), 2_000);
    let whole = reader.high_field(0).unwrap();
    assert_eq!(whole.len(), 2_000);
    read_all(&dict).unwrap();

    // HX0 directly follows HF0 in the TOC; the hot prefix is unchanged.
    let toc = chunk_file::Toc::parse(
        &bytes,
        chunk_file::container::HEADER_SIZE,
        u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
    )
    .unwrap();
    let ids: Vec<[u8; 4]> = toc.iter().map(|m| m.id).collect();
    let hf = ids.iter().position(|id| id == b"HF\0\0").unwrap();
    assert_eq!(&ids[hf + 1], b"HX\0\0");
    assert_eq!(&ids[..4], &[*b"SUMR", *b"META", *b"TIMS", *b"PRIM"]);

    // A small dictionary stays one frame, with no index.
    let small = file_with_big_field(200, 10);
    let reader = ChunkReader::open(&small).unwrap();
    assert!(!reader.has_high_field_index(0));
    assert!(reader.high_field_dict(0).unwrap().is_none());
}

#[test]
fn the_same_rows_write_the_same_dictionary_in_both_layouts() {
    let unframed = with_block_key_bytes(usize::MAX, || file_with_big_field(300, 20));
    let framed = with_block_key_bytes(500, || file_with_big_field(300, 20));
    let a = ChunkReader::open(&unframed).unwrap();
    let b = ChunkReader::open(&framed).unwrap();
    assert!(!a.has_high_field_index(0));
    assert!(b.high_field_dict(0).unwrap().unwrap().num_blocks() > 2);
    assert_eq!(a.high_field(0).unwrap(), b.high_field(0).unwrap());
    assert_eq!(
        zstd::decode_all(a.high_field_raw(0).unwrap()).unwrap(),
        zstd::decode_all(b.high_field_raw(0).unwrap()).unwrap(),
    );
}

#[test]
fn an_index_without_its_field_is_corrupt() {
    let mut bytes = file_with_big_field(2_000, 50);
    // Rename HF0 in the TOC (the TOC carries no CRC; ids stay unique).
    let toc_end = 12 + 12 * (u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize + 1);
    let at = bytes[12..toc_end]
        .chunks(12)
        .position(|e| &e[..4] == b"HF\0\0")
        .unwrap();
    bytes[12 + 12 * at + 1] = b'Q';
    let reader = ChunkReader::open(&bytes).unwrap();
    assert_corrupt(reader.high_field_dict(0), "HX without HF");
}

#[test]
fn the_writer_enforces_the_declared_index_count() {
    use crate::writer::{ChunkCounts, ChunkWriter, ColumnsPresent};
    let big = field(
        &(0..2_000)
            .map(|i| format!("f={i:06}{}", "x".repeat(50)).into_bytes())
            .collect::<Vec<_>>(),
    );
    let small = field(&[b"f=a".to_vec(), b"f=b".to_vec()]);
    let write = |declared: u16, fields: &[&HighField]| -> Result<(), Error> {
        let counts = ChunkCounts {
            primary_index: false,
            columns: ColumnsPresent::default(),
            trace_id_index: false,
            trace_id_bloom: false,
            event_index: false,
            link_index: false,
            trace_rollup: false,
            trace_rollup_stats: false,
            mid_fields: 0,
            high_fields: fields.len() as u16,
            high_field_indexes: declared,
            stream_batches: 1,
        };
        let mut w = ChunkWriter::new(Cursor::new(Vec::new()), counts)?;
        w.summary(&crate::Summary {
            min_timestamp_s: 0,
            max_timestamp_s: 0,
            record_count: 0,
            content_meta: Vec::new(),
        })?;
        w.metadata(&crate::Metadata {
            histogram: crate::Histogram {
                timestamps: Vec::new(),
                counts: Vec::new(),
            },
            id_ranges: crate::IdRanges {
                low_end: crate::KvId(0),
                mid_end: crate::KvId(0),
                high_end: crate::KvId(0),
            },
            tree: crate::SchemaTree::flat(&Vec::new().into()),
            columns: crate::ColumnsTable::default(),
        })?;
        w.timestamps(&[])?;
        w.primary(Vec::<(&str, crate::BitmapValue)>::new())?;
        for f in fields {
            w.add_high_field(f)?;
        }
        w.add_stream_batch(&crate::StreamBatch::for_write(&[]))?;
        w.finish()?;
        Ok(())
    };
    write(1, &[&small, &big]).unwrap();
    assert!(matches!(write(0, &[&big]), Err(Error::WriterMisuse(_))));
    assert!(matches!(write(1, &[&small]), Err(Error::WriterMisuse(_))));
    assert!(matches!(write(2, &[&big]), Err(Error::WriterMisuse(_))));
}

/// A block's key bytes as the index claims them are checked against the
/// frame before anything of that size is reserved: a crafted index is
/// refused without reserving what it claims.
#[test]
fn a_crafted_index_does_not_size_allocations() {
    const LARGE: usize = 256 << 20;
    let (_, payload, index) = three_blocks();
    let mut keys = index.clone();
    for start in &mut keys.key_byte_starts[1..] {
        *start += 3_000_000_000;
    }
    let dict = open(&payload, &keys).unwrap();
    let (got, largest) = crate::tests::alloc_probe::largest_during(|| {
        let mut dec = BlockDecoder::new()?;
        let mut block = DictBlock::default();
        dict.decode_block(0, &mut dec, &mut block)
    });
    assert_corrupt(got, "a block of three billion key bytes");
    assert!(largest < LARGE, "{largest} bytes reserved");
}
