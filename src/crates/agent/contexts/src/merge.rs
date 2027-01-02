// SPDX-License-Identifier: GPL-3.0-or-later
use nd_model::Text;

/// What stands for the part in which merged texts differ. Dashboards show it, and expect it.
const DIFFERENT: &str = "[x]";

/// One text for two: what they have in common at both ends, with `[x]` between (`string_2way_merge()`). Titles and
/// families of a context follow from its instances this way, and those of a context on several hosts too.
pub fn merge_texts(a: &Text, b: &Text) -> Text {
    if a == b || **a == *DIFFERENT {
        return a.clone();
    }
    if **b == *DIFFERENT {
        return b.clone();
    }
    let prefix: usize = a
        .chars()
        .zip(b.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let (rest_a, rest_b) = (&a[prefix..], &b[prefix..]);
    let suffix: usize = rest_a
        .chars()
        .rev()
        .zip(rest_b.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    Text::new(&format!(
        "{}{DIFFERENT}{}",
        &a[..prefix],
        &rest_a[rest_a.len() - suffix..]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values follow from the C function; the first ones are of `/api/v1/contexts` of a C daemon.
    #[test]
    fn texts_are_merged_as_c_merges_them() {
        for (a, b, merged) in [
            ("Disk sda usage", "Disk sdb usage", "Disk sd[x] usage"),
            ("fam one", "fam two", "fam [x]"),
            ("same", "same", "same"),
            ("abc", "abcabc", "abc[x]"),
            ("aa", "aaa", "aa[x]"),
            ("xyz", "abc", "[x]"),
            ("", "abc", "[x]"),
            ("[x]", "abc", "[x]"),
            ("Disk sd[x] usage", "Disk sdc usage", "Disk sd[x] usage"),
            ("größe ä", "größe ö", "größe [x]"),
        ] {
            assert_eq!(&*merge_texts(&a.into(), &b.into()), merged, "{a} + {b}");
        }
    }
}
