// SPDX-License-Identifier: GPL-3.0-or-later
//! The unit tests of `compression.c`, and pieces written by the compressors of the daemon.

use super::*;

/// 32 KiB of chart text that repeats, so that later messages refer back to earlier ones.
fn growing(length: usize) -> Vec<u8> {
    let mut text = vec![b'='; length];
    for (i, c) in text.iter_mut().enumerate().filter(|(i, _)| i % 7 == 0) {
        *c = b'A' + (i % 26) as u8;
    }
    text
}

#[test]
fn a_frame_header_holds_the_length_of_its_data() {
    for length in [1, 127, 128, 16256, 16383] {
        assert_eq!(decode_header(encode_header(length)), Some(length));
    }
    assert_eq!(encode_header(16256), [0xfa, 0x80, 0xff, 0x0a]);
    for bad in [
        [0xfa, 0x80, 0x80, 0x0a],
        [0xfa, 0x01, 0x80, 0x0a],
        [0xfa, 0x81, 0x00, 0x0a],
        [0x7a, 0x81, 0x80, 0x0a],
    ] {
        assert_eq!(decode_header(bad), None);
    }
    assert_eq!(decode_header([0xfa, 0x81, 0x80, b' ']), None);
}

fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// Made by `gzip.c` (level 3) and `lz4.c` (acceleration 1) of the daemon: the second piece refers back to the first.
#[test]
fn pieces_that_c_compressed_are_read() {
    let messages: [&[u8]; 2] = [
        b"BEGIN2 'system.cpu' 1 1700000000 #\nSET2 'user' 10 # A\nEND2\n",
        b"BEGIN2 'system.cpu' 1 1700000001 #\nSET2 'user' 11 # A\nEND2\n",
    ];
    for (algorithm, pieces) in [
        (
            CompressionAlgorithm::Gzip,
            [
                "1f8b0800000000000003727275f7f43352502fae2c2e49cdd54b2e285557305430343780020565ae60d710a082d2e2d422\
                 a0948182b2822397ab9f8b1117000000ffff",
                "72c2afd5105d2b5000a615000000ffff",
            ],
        ),
        (
            CompressionAlgorithm::Lz4,
            [
                "f30a424547494e32202773797374656d2e637075272031203137300100f00c20230a5345543220277573657227203130\
                 202320410a454e44320a",
                "0f3b000c1c313b00b031202320410a454e44320a",
            ],
        ),
    ] {
        let mut decompressor = Decompressor::new(algorithm).unwrap();
        for (piece, message) in pieces.into_iter().zip(messages) {
            assert_eq!(decompressor.decompress(&hex(piece)).unwrap(), message);
        }
    }
}

#[test]
fn messages_of_every_size_survive_compression() {
    for algorithm in CompressionAlgorithm::ALL {
        let mut compressor =
            Compressor::new(algorithm, CompressionLevels::default().of(algorithm)).unwrap();
        let mut decompressor = Decompressor::new(algorithm).unwrap();
        // every size near the ends and a stride between; the history wraps many times
        let sizes = (1..600)
            .chain((600..COMPRESSION_MAX_MSG_SIZE).step_by(211))
            .chain([COMPRESSION_MAX_MSG_SIZE]);
        for size in sizes {
            let text = growing(size);
            let mut frame = Vec::new();
            compressor.compress(&text, &mut frame).unwrap();
            assert_eq!(
                decompressor.decompress(&frame).unwrap(),
                text,
                "{algorithm:?} {size}"
            );
        }
    }
}

#[test]
fn a_frame_takes_no_more_than_a_chunk() {
    for algorithm in CompressionAlgorithm::ALL {
        for (size, accepted) in [
            (COMPRESSION_MAX_CHUNK, true),
            (COMPRESSION_MAX_CHUNK + 1, false),
        ] {
            let mut compressor = Compressor::new(algorithm, 1).unwrap();
            let mut frame = Vec::new();
            compressor.compress(&vec![b'x'; size], &mut frame).unwrap();
            let mut decompressor = Decompressor::new(algorithm).unwrap();
            assert_eq!(
                decompressor.decompress(&frame).is_ok(),
                accepted,
                "{algorithm:?} {size}"
            );
        }
        let mut compressor = Compressor::new(algorithm, 1).unwrap();
        assert!(compressor.compress(b"", &mut Vec::new()).is_err());
        assert!(compressor.compress(&[0; 32769], &mut Vec::new()).is_err());
    }
}

/// Data that does not compress still fits in a frame, at every level a child uses.
#[test]
fn data_that_does_not_compress_fits_in_a_frame() {
    let mut random = nd_test::Random::new(1);
    let noise: Vec<u8> = (0..COMPRESSION_MAX_MSG_SIZE)
        .map(|_| random.number() as u8)
        .collect();
    for algorithm in CompressionAlgorithm::ALL {
        for levels in [CompressionLevels::default(), CompressionLevels::FASTEST] {
            let mut compressor = Compressor::new(algorithm, levels.of(algorithm)).unwrap();
            let mut decompressor = Decompressor::new(algorithm).unwrap();
            for _ in 0..8 {
                let mut frame = Vec::new();
                compressor.compress(&noise, &mut frame).unwrap();
                assert_eq!(
                    decompressor.decompress(&frame).unwrap(),
                    noise,
                    "{algorithm:?}"
                );
            }
        }
    }
}

#[test]
fn junk_never_becomes_more_than_a_chunk() {
    for algorithm in CompressionAlgorithm::ALL {
        for seed in 0..200u32 {
            let junk: Vec<u8> = (0..1 + seed * 37 % 900)
                .map(|i| (i.wrapping_mul(seed.wrapping_mul(2654435761) | 1) >> 7) as u8)
                .collect();
            let mut decompressor = Decompressor::new(algorithm).unwrap();
            if let Ok(plain) = decompressor.decompress(&junk) {
                assert!(!plain.is_empty() && plain.len() <= COMPRESSION_MAX_CHUNK);
            }
        }
    }
    // a small frame that expands to 2 MiB
    let bomb = zstd::bulk::compress(&vec![0u8; 2 << 20], 3).unwrap();
    assert!(bomb.len() < 1000);
    assert!(
        Decompressor::new(CompressionAlgorithm::Zstd)
            .unwrap()
            .decompress(&bomb)
            .is_err()
    );
}

#[test]
fn a_message_is_cut_after_a_newline() {
    let max = COMPRESSION_MAX_MSG_SIZE;
    let mut text = vec![b'a'; max + 10];
    assert_eq!(chunk_length(&text, false), max);
    text[100] = b'\n';
    assert_eq!(chunk_length(&text, false), 101);
    assert_eq!(chunk_length(&text, true), max);
    text[100] = b'a';
    text[0] = b'\n';
    assert_eq!(chunk_length(&text, false), max);
    assert_eq!(chunk_length(&text[..max], false), max);
}

/// Sends `text` through an encoder and a decoder, feeding the decoder `step` bytes at a time.
fn roundtrip(capabilities: Capabilities, text: &[u8], step: usize) {
    let mut encoder = StreamEncoder::new(capabilities, &CompressionLevels::default())
        .unwrap()
        .unwrap();
    let mut decoder = StreamDecoder::new(capabilities).unwrap().unwrap();
    for _ in 0..3 {
        let mut wire = Vec::new();
        encoder.encode(text, &mut wire).unwrap();
        let mut plain = Vec::new();
        for mut piece in wire.chunks(step) {
            while !piece.is_empty() {
                let room = decoder.spare();
                let n = room.len().min(piece.len());
                room[..n].copy_from_slice(&piece[..n]);
                decoder.filled(n);
                piece = &piece[n..];
                while let Some(message) = decoder.next_message().unwrap() {
                    plain.extend_from_slice(message);
                }
            }
        }
        assert_eq!(plain, text);
    }
}

#[test]
fn frames_are_read_however_they_arrive() {
    let text = growing(100_000);
    for algorithm in CompressionAlgorithm::ALL {
        for step in [1, 3, 5000, 1 << 20] {
            roundtrip(algorithm.capability(), &text, step);
        }
    }
    assert!(StreamDecoder::new(Capabilities::V1).unwrap().is_none());

    let feed = |bytes: &[u8]| {
        let mut decoder = StreamDecoder::new(Capabilities::ZSTD).unwrap().unwrap();
        decoder.spare()[..bytes.len()].copy_from_slice(bytes);
        decoder.filled(bytes.len());
        decoder.next_message().map(|m| m.map(<[u8]>::to_vec))
    };
    assert_eq!(feed(b"BEGIN"), Err(CompressionError::BadHeader));
    assert_eq!(
        feed(&encode_header(16256)),
        Err(CompressionError::TooBig(16256))
    );
    assert_eq!(feed(&encode_header(16255)), Ok(None));
}

#[test]
fn the_parent_chooses_the_compression_by_its_order() {
    use CompressionAlgorithm::*;
    let all = Capabilities::COMPRESSIONS | Capabilities::BINARY;
    let order = CompressionOrder::parse(" GZIP nope gzip,lz4 brotli");
    assert_eq!(order.algorithms(), [Gzip, Brotli, Zstd, Lz4]);
    assert_eq!(CompressionOrder::parse(""), CompressionOrder::default());
    assert_eq!(
        select_receiver_compression(all, true, &order),
        Capabilities::GZIP | Capabilities::BINARY
    );
    assert_eq!(
        select_receiver_compression(all, false, &order),
        Capabilities::BINARY
    );
    assert_eq!(CompressionAlgorithm::from_capabilities(all), Some(Zstd));
    assert_eq!(
        CompressionAlgorithm::from_capabilities(all - Capabilities::ZSTD),
        Some(Lz4)
    );
}
