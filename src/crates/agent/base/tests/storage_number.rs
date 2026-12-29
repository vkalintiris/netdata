// SPDX-License-Identifier: GPL-3.0-or-later
use nd_base::{SnFlags, StorageNumber};

/// The digest that the C implementation gives for the same inputs. The C side is `pack_storage_number()` and
/// `unpack_storage_number()` of the reference daemon, driven by the same generator.
const C_DIGEST: u64 = 0x32f2_17ec_ed8c_af6b;

fn random(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn value(i: u64, state: &mut u64) -> f64 {
    let r = random(state);
    match i % 4 {
        0 => f64::from_bits(r),
        1 => r as i64 as f64 / 1e6,
        2 => (r % 40_000_000) as f64 / 2.0,
        _ => {
            let fraction = (r >> 12) as f64 / 4_503_599_627_370_496.0;
            let scaled = fraction * 2f64.powi((r & 127) as i32 - 40);
            if (r >> 8) & 1 == 1 { -scaled } else { scaled }
        }
    }
}

fn mix(digest: u64, bits: u64) -> u64 {
    (digest ^ bits).wrapping_mul(0x100_0000_01b3)
}

fn bits(value: f64) -> u64 {
    if value.is_nan() { 1 } else { value.to_bits() }
}

#[test]
#[ignore = "compares 200 million numbers with a digest from the C code"]
fn matches_the_c_implementation() {
    let mut state = 0x9E37_79B9_7F4A_7C15;
    let mut digest = 0xcbf2_9ce4_8422_2325;
    for i in 0..100_000_000u64 {
        let packed = StorageNumber::pack(value(i, &mut state), SnFlags(((i & 3) as u32) << 24));
        digest = mix(digest, u64::from(packed.0));
        digest = mix(digest, bits(packed.unpack()));
    }
    for raw in (0..1u64 << 32).step_by(43) {
        digest = mix(digest, bits(StorageNumber(raw as u32).unpack()));
    }
    assert_eq!(digest, C_DIGEST);
}

#[test]
fn known_numbers() {
    let pack = |value| StorageNumber::pack(value, SnFlags::DEFAULT);
    assert_eq!(pack(f64::NAN), StorageNumber::EMPTY);
    assert_eq!(pack(f64::INFINITY), StorageNumber::EMPTY);
    assert!(StorageNumber::EMPTY.unpack().is_nan());
    assert_eq!(pack(0.0).0, SnFlags::DEFAULT.0);
    let anomalous_zero = StorageNumber::pack(0.0, SnFlags::NONE);
    assert!(anomalous_zero.exists() && anomalous_zero.is_anomalous());
    for value in [1.0, -1.0, 0.5, 1234.5, -16_777_215.0, 1e14] {
        assert_eq!(pack(value).unpack(), value);
    }
}
