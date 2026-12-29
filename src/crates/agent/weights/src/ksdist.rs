// SPDX-License-Identifier: GPL-3.0-or-later
//! The complementary cumulative distribution of the two-sided Kolmogorov-Smirnov statistic,
//! `P(D_n >= x)`. C: `KSfbar()` of `KolmogorovSmirnovDist.c`.
//!
//! A port of the program of Richard Simard and Pierre L'Ecuyer (Université de Montréal, 2010, GPL-3),
//! "Computing the Two-Sided Kolmogorov-Smirnov Distribution", which includes the matrix algorithm of
//! G. Marsaglia, Wai Wan Tsang and Jingbo Wang. Operations are kept in their order.

use std::f64::consts::{LN_2, PI};

/// Up to this `n` the exact algorithms are used.
const EXACT: usize = 500;
/// Above this `n` only asymptotic formulas are used.
const KOLMOGOROV: usize = 100_000;

/// `ln(n!)` for small `n`.
#[allow(clippy::excessive_precision, clippy::approx_constant)]
const LN_FACTORIAL: [f64; 31] = [
    0.,
    0.,
    0.6931471805599453,
    1.791759469228055,
    3.178053830347946,
    4.787491742782046,
    6.579251212010101,
    8.525161361065415,
    10.60460290274525,
    12.80182748008147,
    15.10441257307552,
    17.50230784587389,
    19.98721449566188,
    22.55216385312342,
    25.19122118273868,
    27.89927138384088,
    30.67186010608066,
    33.50507345013688,
    36.39544520803305,
    39.33988418719949,
    42.33561646075348,
    45.3801388984769,
    48.47118135183522,
    51.60667556776437,
    54.7847293981123,
    58.00360522298051,
    61.26170176100199,
    64.55753862700632,
    67.88974313718154,
    71.257038967168,
    74.65823634883016,
];

fn ln_factorial(n: usize) -> f64 {
    if let Some(&known) = LN_FACTORIAL.get(n) {
        return known;
    }
    let x = (n + 1) as f64;
    let y = 1.0 / (x * x);
    let z = ((-(5.95238095238E-4 * y) + 7.936500793651E-4) * y - 2.7777777777778E-3) * y
        + 8.3333333333333E-2;
    ((x - 0.5) * x.ln() - x) + 9.1893853320467E-1 + z / x
}

/// `P(D_n >= x)` for a sample of `n`; `n` is at least 1.
pub(crate) fn complement(n: usize, x: f64) -> f64 {
    let w = n as f64 * x * x;
    if w >= 370.0 || x >= 1.0 {
        return 0.0;
    }
    if w <= 0.0274 || x <= 0.5 / n as f64 {
        return 1.0;
    }
    if n == 1 {
        return 2.0 - 2.0 * x;
    }
    if x <= 1.0 / n as f64 {
        let t = 2.0 * x * n as f64 - 1.0;
        return if n <= EXACT {
            1.0 - factorial_ratio(n) * t.powf(n as f64)
        } else {
            1.0 - (ln_factorial(n) + n as f64 * (t / n as f64).ln()).exp()
        };
    }
    if x >= 1.0 - 1.0 / n as f64 {
        return 2.0 * (1.0 - x).powf(n as f64);
    }

    if n <= EXACT {
        if w < 4.0 {
            1.0 - cdf(n, x)
        } else {
            2.0 * upper_tail(n, x)
        }
    } else if w >= 2.65 {
        2.0 * upper_tail(n, x)
    } else {
        1.0 - cdf(n, x)
    }
}

/// `n! / n^n`
fn factorial_ratio(n: usize) -> f64 {
    let size = n as f64;
    (2..=n).fold(1.0 / size, |acc, i| acc * (i as f64 / size))
}

/// The cumulative distribution in the middle range, where [`complement`] does not answer by itself.
fn cdf(n: usize, x: f64) -> f64 {
    let w = n as f64 * x * x;
    if n <= EXACT {
        if w < 0.754693 {
            durbin(n, x)
        } else {
            pomeranz(n, x)
        }
    } else if w * x * n as f64 <= 7.0 && n <= KOLMOGOROV {
        durbin(n, x)
    } else {
        pelz(n, x)
    }
}

/// One side of the upper tail, by Smirnov's stable formula.
fn upper_tail(n: usize, x: f64) -> f64 {
    const EPSILON: f64 = 1.0E-12;
    let size = n as f64;
    let mut jmax = (size * (1.0 - x)) as usize;
    // avoids log(0) for j = jmax
    if (1.0 - x - jmax as f64 / size) <= 0.0 {
        jmax = jmax.saturating_sub(1);
    }
    let divisor = if n > 3000 { 2 } else { 3 };
    let term = |j: usize, log_combinations: f64| {
        let q = j as f64 / size + x;
        (log_combinations + (j as f64 - 1.0) * q.ln() + (size - j as f64) * (-q).ln_1p()).exp()
    };

    let mut sum = 0.0;
    let mut j = jmax / divisor + 1;
    let mut log_combinations = ln_factorial(n) - ln_factorial(j) - ln_factorial(n - j.min(n));
    let largest = log_combinations;
    while j <= jmax {
        let t = term(j, log_combinations);
        sum += t;
        log_combinations += ((size - j as f64) / (j as f64 + 1.0)).ln();
        if t <= sum * EPSILON {
            break;
        }
        j += 1;
    }

    let mut j = jmax / divisor;
    log_combinations = largest + ((j as f64 + 1.0) / (size - j as f64)).ln();
    while j > 0 {
        let t = term(j, log_combinations);
        sum += t;
        log_combinations += (j as f64 / (size - j as f64 + 1.0)).ln();
        if t <= sum * EPSILON {
            break;
        }
        j -= 1;
    }

    sum *= x;
    // the term of j = 0
    sum + (size * (-x).ln_1p()).exp()
}

/// The lower tail approximation of W. Pelz and I. J. Good (1976).
fn pelz(n: usize, x: f64) -> f64 {
    const TERMS: usize = 20;
    const EPS: f64 = 1.0e-10;
    let c = (2.0 * PI).sqrt();
    let c2 = (PI / 2.0).sqrt();
    let pi2 = PI * PI;
    let pi4 = pi2 * pi2;
    let size = n as f64;
    let root = size.sqrt();
    let z = root * x;
    let z2 = z * z;
    let z4 = z2 * z2;
    let z6 = z4 * z2;
    let w = pi2 / (2.0 * z * z);

    let mut sum = 0.0;
    let mut term = 1.0_f64;
    let mut j = 0;
    while j <= TERMS && term > EPS * sum {
        let ti = j as f64 + 0.5;
        term = (-ti * ti * w).exp();
        sum += term;
        j += 1;
    }
    sum *= c / z;

    // a series that starts at j and stops when a term no longer counts
    let series = |mut j: usize, value: &dyn Fn(usize) -> f64| {
        let mut term = 1.0_f64;
        let mut total = 0.0_f64;
        while j <= TERMS && term.abs() > EPS * total.abs() {
            term = value(j);
            total += term;
            j += 1;
        }
        total
    };

    let tom = series(0, &|j| {
        let ti = j as f64 + 0.5;
        (pi2 * ti * ti - z2) * (-ti * ti * w).exp()
    });
    sum += tom * c2 / (root * 3.0 * z4);

    let tom = series(0, &|j| {
        let ti = j as f64 + 0.5;
        let term = 6.0 * z6
            + 2.0 * z4
            + pi2 * (2.0 * z4 - 5.0 * z2) * ti * ti
            + pi4 * (1.0 - 2.0 * z2) * ti * ti * ti * ti;
        term * (-ti * ti * w).exp()
    });
    sum += tom * c2 / (size * 36.0 * z * z6);

    let tom = series(1, &|j| {
        let ti = j as f64;
        pi2 * ti * ti * (-ti * ti * w).exp()
    });
    sum -= tom * c2 / (size * 18.0 * z * z2);

    let tom = series(0, &|j| {
        let ti = j as f64 + 0.5;
        let ti = ti * ti;
        let term = -30.0 * z6 - 90.0 * z6 * z2
            + pi2 * (135.0 * z4 - 96.0 * z6) * ti
            + pi4 * (212.0 * z4 - 60.0 * z2) * ti * ti
            + pi2 * pi4 * ti * ti * ti * (5.0 - 30.0 * z2);
        term * (-ti * w).exp()
    });
    sum += tom * c2 / (root * size * 3240.0 * z4 * z6);

    let tom = series(1, &|j| {
        let ti = (j * j) as f64;
        (3.0 * pi2 * ti * z2 - pi4 * ti * ti) * (-ti * w).exp()
    });
    sum += tom * c2 / (root * size * 108.0 * z6);

    sum
}

/// The limits of the sums of the Pomeranz recursion.
struct Limits {
    a: Vec<f64>,
    floor: Vec<isize>,
    ceil: Vec<isize>,
}

impl Limits {
    fn new(n: usize, t: f64) -> Self {
        let size = 2 * n + 3;
        let ell = t as isize;
        let mut z = t - ell as f64;
        let w = t.ceil() - t;

        let mut floor = vec![0; size];
        let mut ceil = vec![0; size];
        for (i, (low, high)) in floor.iter_mut().zip(&mut ceil).enumerate().skip(1) {
            let half = (i / 2) as isize;
            let even = i % 2 == 0;
            (*low, *high) = if z > 0.5 {
                if even {
                    (half - 2 - ell, half + ell)
                } else {
                    (half - 1 - ell, half + 1 + ell)
                }
            } else if z > 0.0 {
                (half - 1 - ell, if i == 1 { 1 + ell } else { half + ell })
            } else if even {
                (half - 1 - ell, half - 1 + ell)
            } else {
                (half - ell, half + ell)
            };
        }

        if w < z {
            z = w;
        }
        let mut a = vec![0.0; size];
        for i in 2..size {
            a[i] = match i {
                2 => z,
                3 => 1.0 - z,
                _ if i == size - 1 => n as f64,
                _ => a[i - 2] + 1.0,
            };
        }
        Self { a, floor, ceil }
    }
}

/// The recursion of J. Pomeranz (1974); `n` is at most [`EXACT`].
fn pomeranz(n: usize, x: f64) -> f64 {
    const EPS: f64 = 1.0e-15;
    const EXPONENT: i32 = 350;
    let renormalize = 2.0_f64.powi(EXPONENT);
    let size = n as f64;
    let limits = Limits::new(n, size * x);
    let width = n + 2;

    // H[s][k] = (A[i] - A[i-1])^k / k! for the four differences that occur
    let powers = |w: f64| {
        let mut h = vec![0.0; width];
        h[0] = 1.0;
        for j in 1..width {
            h[j] = w * h[j - 1] / j as f64;
        }
        h
    };
    let second = limits.a[2];
    let h = [
        powers(2.0 * second / size),
        powers((1.0 - 2.0 * second) / size),
        powers(second / size),
        powers(0.0),
    ];

    // two rows of V that take turns; entries outside a round's range keep their old values
    let mut previous = vec![0.0; width];
    let mut current = vec![0.0; width];
    current[1] = renormalize;
    let mut renormalized = 1;

    for i in 2..=2 * n + 2 {
        let low = (2 + limits.floor[i]).max(1) as usize;
        let high = limits.ceil[i].min(n as isize + 1).max(0) as usize;
        let from = (2 + limits.floor[i - 1]).max(1) as usize;
        let to = limits.ceil[i - 1];

        let w = (limits.a[i] - limits.a[i - 1]) / size;
        let step = h.iter().find(|h| (w - h[1]).abs() <= EPS).unwrap_or(&h[3]);

        std::mem::swap(&mut previous, &mut current);
        let mut smallest = renormalize;
        for j in low..=high {
            let last = to.min(j as isize);
            let mut sum = 0.0;
            let mut k = last;
            while k >= from as isize {
                let k_index = k as usize;
                sum += previous[k_index] * step[j - k_index];
                k -= 1;
            }
            current[j] = sum;
            if sum < smallest {
                smallest = sum;
            }
        }
        if smallest < 1.0e-280 {
            for value in current.iter_mut().take(high + 1).skip(low) {
                *value *= renormalize;
            }
            renormalized += 1;
        }
    }

    let log = ln_factorial(n) - f64::from(renormalized * EXPONENT) * LN_2 + current[n + 1].ln();
    if log >= 0.0 { 1.0 } else { log.exp() }
}

const NORM: f64 = 1.0e140;
const INORM: f64 = 1.0e-140;
const LOG_NORM: i32 = 140;

fn multiply(a: &[f64], b: &[f64], m: usize) -> Vec<f64> {
    let mut c = vec![0.0; m * m];
    for i in 0..m {
        for j in 0..m {
            let mut s = 0.0;
            for k in 0..m {
                s += a[i * m + k] * b[k * m + j];
            }
            c[i * m + j] = s;
        }
    }
    c
}

/// `a^n` as a matrix and a power of ten.
fn power(a: &[f64], m: usize, n: usize) -> (Vec<f64>, i32) {
    if n <= 1 {
        return (a.to_vec(), 0);
    }
    let center = (m / 2) * m + m / 2;
    let renormalize = |v: &mut Vec<f64>, exponent: &mut i32| {
        if v[center] > NORM {
            v.iter_mut().for_each(|x| *x *= INORM);
            *exponent += LOG_NORM;
        }
    };
    let (half, exponent) = power(a, m, n / 2);
    let mut square = multiply(&half, &half, m);
    let mut exponent = 2 * exponent;
    renormalize(&mut square, &mut exponent);
    let mut result = if n.is_multiple_of(2) {
        square
    } else {
        multiply(a, &square, m)
    };
    renormalize(&mut result, &mut exponent);
    (result, exponent)
}

/// The matrix algorithm of J. Durbin; the matrix is small because `n * d` is small where it is used.
fn durbin(n: usize, d: f64) -> f64 {
    let size = n as f64;
    let k = (size * d) as usize + 1;
    let m = 2 * k - 1;
    let h = k as f64 - size * d;

    let mut matrix = vec![0.0; m * m];
    for i in 0..m {
        for j in 0..m {
            matrix[i * m + j] = if j > i + 1 { 0.0 } else { 1.0 };
        }
    }
    for i in 0..m {
        matrix[i * m] -= h.powf((i + 1) as f64);
        matrix[(m - 1) * m + i] -= h.powf((m - i) as f64);
    }
    matrix[(m - 1) * m] += if 2.0 * h - 1.0 > 0.0 {
        (2.0 * h - 1.0).powf(m as f64)
    } else {
        0.0
    };
    for i in 0..m {
        for j in 0..m {
            for g in 1..(i + 2).saturating_sub(j) {
                matrix[i * m + j] /= g as f64;
            }
        }
    }

    let (q, mut exponent) = power(&matrix, m, n);
    let mut s = q[(k - 1) * m + k - 1];
    for i in 1..=n {
        s = s * i as f64 / size;
        if s < INORM {
            s *= NORM;
            exponent -= LOG_NORM;
        }
    }
    s * 10.0_f64.powf(f64::from(exponent))
}
