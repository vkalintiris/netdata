// SPDX-License-Identifier: GPL-3.0-or-later
//! Results printed by the C build.

use super::*;

#[test]
fn encoding() {
    assert_eq!(encode("a b+c/é~"), b"a+b%2bc%2f%c3%a9~");
    let mut out = Vec::new();
    key_value_into(&mut out, "k", "");
    assert_eq!(out, b"k=");
}
