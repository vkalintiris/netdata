use super::*;

/// The set's suggestions as (rank, text, cut), and its truncation.
fn listed(set: Bounded<usize, ()>) -> (Vec<(usize, String, bool)>, bool) {
    let truncated = set.truncated;
    let mut out = Vec::new();
    for ranked in set.into_ranked() {
        out.push((ranked.rank, ranked.text.into(), ranked.cut));
    }
    (out, truncated)
}

// Each file's values offered to a list of its own, the lists absorbed in
// file order, give what offering every value to one list gives: generated
// files whose values repeat across files, in byte order within a file, some
// longer than the display limit and sharing its prefix.
#[test]
fn lists_absorbed_in_order_are_one_list() {
    let long = "x".repeat(DISPLAY_MAX_BYTES);
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    for _ in 0..300 {
        let k = 1 + next(6);
        let mut files: Vec<Vec<String>> = Vec::new();
        for _ in 0..1 + next(5) {
            let mut values = Vec::new();
            for _ in 0..next(10) {
                let value = match next(4) {
                    0 => format!("{long}{}", next(3)),
                    _ => format!("v{}", next(12)),
                };
                values.push(value);
            }
            values.sort();
            values.dedup();
            files.push(values);
        }

        let mut one = Bounded::new(Some(k));
        let mut absorbed = Bounded::new(Some(k));
        for (rank, values) in files.iter().enumerate() {
            let mut own = Bounded::new(Some(k));
            for value in values {
                one.offer(value, rank, ());
                own.offer(value, rank, ());
            }
            absorbed.absorb(own);
        }
        assert_eq!(listed(absorbed), listed(one), "k {k}, files {files:?}");
    }
}
