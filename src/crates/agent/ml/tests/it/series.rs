//! Repeatable series of several kinds, for the fixtures made with C.

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn unit(&mut self) -> f64 {
        (self.next() % 1_000_000) as f64 / 1e6
    }
}

/// Kinds of series: noisy wave, rare spikes on zero, growing counter rate, steps, few integers, huge, gaps.
pub fn series(kind: u64, n: usize, r: &mut Rng) -> Vec<f64> {
    let mut level = 100.0;
    (0..n)
        .map(|i| match kind {
            0 => 50.0 + 20.0 * ((i % 90) as f64 / 90.0) + r.unit() * 5.0,
            1 => {
                if r.next().is_multiple_of(200) {
                    1000.0
                } else {
                    0.0
                }
            }
            2 => {
                level += r.unit() * 3.0 - 1.4;
                level
            }
            3 => ((i / 500) % 3) as f64 * 10.0 + (r.next() % 3) as f64,
            4 => (r.next() % 5) as f64,
            5 => 1e12 + r.unit() * 1e9,
            _ => {
                if r.next().is_multiple_of(30) || i < 40 {
                    f64::NAN
                } else {
                    r.unit() * 100.0
                }
            }
        })
        .collect()
}

/// The series that decisions are judged on: the kind of the training data, with stretches that are far off.
pub fn judged(kind: u64, n: usize, r: &mut Rng) -> Vec<f64> {
    let mut stream = series(kind, n, r);
    for (i, value) in stream.iter_mut().enumerate() {
        if (200..230).contains(&i) || (400..700).contains(&i) && i % 3 == 0 {
            *value = *value * 7.0 + 500.0 + r.unit() * 300.0;
        }
    }
    stream
}
