// SPDX-License-Identifier: GPL-3.0-or-later
//! The arguments of a process as the kernel gives them, made one line.

/// Readers of the list have limits for a line.
pub const MAX: usize = 8191;

/// Arguments end with a zero byte. The line is a field of a list with `|` between the fields.
pub fn in_one_line(command_line: &[u8]) -> String {
    let line: Vec<u8> = command_line
        .iter()
        .map(|byte| match byte {
            0 => b' ',
            b'|' => b'_',
            control if control.is_ascii_control() => b'_',
            other => *other,
        })
        .collect();
    String::from_utf8_lossy(line.trim_ascii()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_fits_into_a_field() {
        assert_eq!(in_one_line(b"sh\0-c\0a | b\nc\0"), "sh -c a _ b_c");
        assert_eq!(
            in_one_line(b"nginx: master process\0\0\0"),
            "nginx: master process"
        );
        assert_eq!(in_one_line(b""), "");
        assert_eq!(in_one_line(b"\0\0"), "");
        assert_eq!(in_one_line("ü\0".as_bytes()), "ü");
        assert_eq!(in_one_line(b"a\xff"), "a\u{fffd}");
    }
}
