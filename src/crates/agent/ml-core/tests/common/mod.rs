//! The input generator the C harness used, so that golden files hold results only.

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

/// Kinds: small integer counters (many ties), fractions, zeros with spikes, huge and tiny.
pub fn values(seed: u64, kind: u64, n: usize) -> Vec<f64> {
    let mut rng = Rng(seed);
    (0..n)
        .map(|_| {
            let x = rng.next();
            match kind {
                0 => (x % 4) as f64,
                1 => (x % 1_000_003) as f64 / 997.0,
                2 if x.is_multiple_of(50) => (x % 7) as f64 * 1000.5,
                2 => 0.0,
                _ => {
                    let scale = if x & 1 != 0 { 1e12 } else { 1e-9 };
                    let sign = if x & 2 != 0 { -1.0 } else { 1.0 };
                    ((x % 100_000) as f64 / 3.0) * scale * sign
                }
            }
        })
        .collect()
}

pub const FNV_START: u64 = 1469598103934665603;

pub fn fnv(mut hash: u64, value: u64) -> u64 {
    for byte in value.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(1099511628211);
    }
    hash
}
