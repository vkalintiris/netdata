// SPDX-License-Identifier: GPL-3.0-or-later

/// The lines that differ, as `diff` marks them, each with its number, and in netdata.conf its section.
pub fn difference(stored: &str, found: &str) -> String {
    let (old, new): (Vec<&str>, Vec<&str>) = (stored.lines().collect(), found.lines().collect());
    // how many lines the rests from here on have in common, in their order
    let mut common = vec![vec![0u32; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i][j] = match old[i] == new[j] {
                true => common[i + 1][j + 1] + 1,
                false => common[i + 1][j].max(common[i][j + 1]),
            };
        }
    }
    let section = |lines: &[&str], to: usize| {
        let name = lines[..to].iter().rev().find(|l| l.starts_with('['));
        name.copied().unwrap_or("").to_owned()
    };
    let (mut i, mut j, mut said) = (0, 0, String::new());
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            (i, j) = (i + 1, j + 1);
        } else if j == new.len() || (i < old.len() && common[i + 1][j] >= common[i][j + 1]) {
            said += &format!("- {} line {}: {}\n", section(&old, i), i + 1, old[i]);
            i += 1;
        } else {
            said += &format!("+ {} line {}: {}\n", section(&new, j), j + 1, new[j]);
            j += 1;
        }
    }
    said
}
