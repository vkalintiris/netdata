// SPDX-License-Identifier: GPL-3.0-or-later
//! The `std::sort` of libstdc++.
//!
//! The k-means seeding picks one element of a sorted list whose keys repeat often, so which
//! of the equal elements it gets depends on the exact algorithm. This is introsort as in
//! `bits/stl_algo.h` and `bits/stl_heap.h` of GCC.

const THRESHOLD: usize = 16;

/// `less` must be a strict weak order: the unguarded loops rely on it.
pub(crate) fn unstable_sort_like_libstdcxx<T: Copy>(v: &mut [T], less: impl Fn(&T, &T) -> bool) {
    if v.is_empty() {
        return;
    }

    introsort(v, 0, v.len(), 2 * v.len().ilog2(), &less);

    if v.len() > THRESHOLD {
        insertion_sort(&mut v[..THRESHOLD], &less);
        for i in THRESHOLD..v.len() {
            linear_insert(v, i, &less);
        }
    } else {
        insertion_sort(v, &less);
    }
}

fn introsort<T: Copy>(
    v: &mut [T],
    first: usize,
    mut last: usize,
    mut depth: u32,
    less: &impl Fn(&T, &T) -> bool,
) {
    while last - first > THRESHOLD {
        if depth == 0 {
            heap_sort(&mut v[first..last], less);
            return;
        }
        depth -= 1;

        let mid = first + (last - first) / 2;
        median_to_first(v, first, first + 1, mid, last - 1, less);
        let cut = partition(v, first + 1, last, first, less);
        introsort(v, cut, last, depth, less);
        last = cut;
    }
}

fn median_to_first<T>(
    v: &mut [T],
    result: usize,
    a: usize,
    b: usize,
    c: usize,
    less: &impl Fn(&T, &T) -> bool,
) {
    let median = if less(&v[a], &v[b]) {
        if less(&v[b], &v[c]) {
            b
        } else if less(&v[a], &v[c]) {
            c
        } else {
            a
        }
    } else if less(&v[a], &v[c]) {
        a
    } else if less(&v[b], &v[c]) {
        c
    } else {
        b
    };
    v.swap(result, median);
}

/// The pivot stays at `pivot`, which is outside `first..last`.
fn partition<T>(
    v: &mut [T],
    mut first: usize,
    mut last: usize,
    pivot: usize,
    less: &impl Fn(&T, &T) -> bool,
) -> usize {
    loop {
        while less(&v[first], &v[pivot]) {
            first += 1;
        }
        last -= 1;
        while less(&v[pivot], &v[last]) {
            last -= 1;
        }
        if first >= last {
            return first;
        }
        v.swap(first, last);
        first += 1;
    }
}

/// Moves `v[at]` left. Something not greater than it must exist to its left.
fn linear_insert<T: Copy>(v: &mut [T], mut at: usize, less: &impl Fn(&T, &T) -> bool) {
    let value = v[at];
    while less(&value, &v[at - 1]) {
        v[at] = v[at - 1];
        at -= 1;
    }
    v[at] = value;
}

fn insertion_sort<T: Copy>(v: &mut [T], less: &impl Fn(&T, &T) -> bool) {
    for i in 1..v.len() {
        if less(&v[i], &v[0]) {
            v[..=i].rotate_right(1);
        } else {
            linear_insert(v, i, less);
        }
    }
}

fn heap_sort<T: Copy>(v: &mut [T], less: &impl Fn(&T, &T) -> bool) {
    let len = v.len();
    if len < 2 {
        return;
    }

    for parent in (0..=(len - 2) / 2).rev() {
        let value = v[parent];
        adjust_heap(v, parent, len, value, less);
    }
    for last in (1..len).rev() {
        let value = v[last];
        v[last] = v[0];
        adjust_heap(v, 0, last, value, less);
    }
}

fn adjust_heap<T: Copy>(
    v: &mut [T],
    mut hole: usize,
    len: usize,
    value: T,
    less: &impl Fn(&T, &T) -> bool,
) {
    let top = hole;
    let mut child = hole;
    while child < (len - 1) / 2 {
        child = 2 * (child + 1);
        if less(&v[child], &v[child - 1]) {
            child -= 1;
        }
        v[hole] = v[child];
        hole = child;
    }
    if len & 1 == 0 && child == (len - 2) / 2 {
        child = 2 * (child + 1);
        v[hole] = v[child - 1];
        hole = child - 1;
    }

    while hole > top && less(&v[(hole - 1) / 2], &value) {
        v[hole] = v[(hole - 1) / 2];
        hole = (hole - 1) / 2;
    }
    v[hole] = value;
}

#[cfg(test)]
mod tests {
    use super::unstable_sort_like_libstdcxx as sort;
    use std::cell::{Cell, RefCell};

    fn fnv(mut hash: u64, value: u64) -> u64 {
        for byte in value.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(1099511628211);
        }
        hash
    }

    const START: u64 = 1469598103934665603;

    /// McIlroy's adversary drives quicksort into its worst case, which reaches the
    /// heapsort fallback. The expected values come from a C++ program running the same
    /// adversary against `std::sort` of GCC 14.2 and hashing the resulting order.
    #[test]
    fn orders_as_libstdcxx() {
        let golden = include_str!("../tests/fixtures/sort.txt");
        let mut lines = golden.lines();

        for n in [2usize, 16, 17, 100, 1000, 5000] {
            let gas = n as i64;
            let values = RefCell::new(vec![gas; n]);
            let solid = Cell::new(0);
            let candidate = Cell::new(0);
            let calls = Cell::new(0usize);
            let mut order: Vec<usize> = (0..n).collect();
            sort(&mut order, |&x, &y| {
                calls.set(calls.get() + 1);
                let mut val = values.borrow_mut();
                if val[x] == gas && val[y] == gas {
                    let frozen = if x == candidate.get() { x } else { y };
                    val[frozen] = solid.replace(solid.get() + 1);
                }
                if val[x] == gas {
                    candidate.set(x);
                } else if val[y] == gas {
                    candidate.set(y);
                }
                val[x] < val[y]
            });
            let values = values.into_inner();
            let digest = order.iter().fold(START, |h, &i| fnv(h, i as u64));
            let digest = values.iter().fold(digest, |h, &v| fnv(h, v as u64));
            assert_eq!(
                lines.next().unwrap(),
                format!("adversary {n} {digest:016x} calls={}", calls.get())
            );

            for modulus in [1, 2, 5, 37] {
                let mut keys: Vec<(usize, i64)> =
                    (0..n).map(|i| (i, values[i] % modulus)).collect();
                sort(&mut keys, |a, b| a.1 < b.1);
                let digest = keys.iter().fold(START, |h, e| fnv(h, e.0 as u64));
                assert_eq!(
                    lines.next().unwrap(),
                    format!("ties {n} {modulus} {digest:016x}")
                );
            }
        }
    }
}
