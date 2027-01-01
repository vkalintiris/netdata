// SPDX-License-Identifier: GPL-3.0-or-later
//! What macOS answers about the arguments of a process (`KERN_PROCARGS2`). This asks nothing of it, so its tests run everywhere.
//!
//! The answer is the number of arguments, then a copy of the stack of the process from its start: the path of the program,
//! the arguments, and **the environment, which can hold passwords and must never get out**. The border between the last two is
//! marked by nothing but the number of arguments.

/// Bytes of the number of arguments.
const NUMBER: usize = size_of::<i32>();
/// The first argument begins at a multiple of this, counted from the path.
const ALIGNMENT: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcArgs<'a> {
    /// As the program was started: it can be relative, or a link.
    pub path: &'a [u8],
    /// Each with a zero at its end. Empty when it is not sure which they are.
    pub arguments: &'a [u8],
}

/// None when there is not even a path.
pub fn parse(answer: &[u8]) -> Option<ProcArgs<'_>> {
    let (count, strings) = answer.split_first_chunk::<NUMBER>()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let length = strings.iter().position(|byte| *byte == 0)?;
    let (path, _) = strings.split_at_checked(length)?;
    let arguments = find_arguments(strings, path, count).unwrap_or_default();
    (!path.is_empty()).then_some(ProcArgs { path, arguments })
}

/// The first argument can be empty, and is then not to be told from the zeros before it: so its place is calculated. One that
/// is skipped would let in the first variable of the environment.
fn find_arguments<'a>(strings: &'a [u8], path: &[u8], count: usize) -> Option<&'a [u8]> {
    let start = (path.len() + 1).next_multiple_of(ALIGNMENT);
    let (before, strings) = strings.split_at_checked(start)?;
    if before.iter().skip(path.len()).any(|byte| *byte != 0) {
        return None;
    }
    let mut renamed = false;
    let mut end = 0;
    let arguments = strings.split_inclusive(|byte| *byte == 0);
    for (place, argument) in arguments.take(count).enumerate() {
        // the last one, without a zero, was cut
        let text = argument.strip_suffix(&[0])?;
        if place == 0 {
            renamed = file_name(text) != file_name(path);
        } else if renamed && is_variable(text) {
            break;
        }
        end += argument.len();
    }
    strings.get(..end)
}

/// A program can write a title over its arguments, as Perl does for `$0`. One that takes the place of all of them leaves fewer
/// strings than were counted, and the count then reaches into the environment. So behind a first argument that is not the
/// name of the program, what looks like a variable ends the arguments.
fn is_variable(text: &[u8]) -> bool {
    let name = text.split(|byte| *byte == b'=').next().unwrap_or_default();
    let is_name = name
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
    is_name && !name.is_empty() && name.len() < text.len()
}

/// Shells that somebody logs in with have a dash before their name.
fn file_name(path: &[u8]) -> &[u8] {
    let name = path.rsplit(|byte| *byte == b'/').next().unwrap_or(path);
    name.strip_prefix(b"-").unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(count: i32, path: &str, strings: &[&str]) -> Vec<u8> {
        let mut answer = count.to_ne_bytes().to_vec();
        answer.extend(path.as_bytes());
        answer.resize(NUMBER + (path.len() + 1).next_multiple_of(8), 0);
        for string in strings {
            answer.extend(string.as_bytes());
            answer.push(0);
        }
        answer
    }

    fn arguments(count: i32, path: &str, strings: &[&str]) -> String {
        let answer = answer(count, path, strings);
        let found = parse(&answer).unwrap();
        assert_eq!(found.path, path.as_bytes());
        String::from_utf8(found.arguments.into()).unwrap()
    }

    #[test]
    fn arguments_end_where_the_environment_begins() {
        // paths of all lengths, as the place of the first argument follows from it
        for length in 1..20 {
            let path = format!("/{}", "x".repeat(length));
            let found = arguments(2, &path, &[&path, "A=1", "SECRET=s"]);
            assert_eq!(found, format!("{path}\0A=1\0"));
        }
        assert_eq!(arguments(0, "/bin/a", &["SECRET=s"]), "");
    }

    #[test]
    fn empty_arguments_count() {
        let strings = ["a", "", "b", "", "SECRET=s"];
        assert_eq!(arguments(4, "/bin/a", &strings), "a\0\0b\0\0");
        for path in ["/bin/a", "/bin/ab", "/bin/abc"] {
            assert_eq!(arguments(2, path, &["", "b", "SECRET=s"]), "\0b\0");
            assert_eq!(arguments(1, path, &["", "SECRET=s"]), "\0");
        }
    }

    #[test]
    fn a_title_in_place_of_all_arguments_lets_nothing_in() {
        let title = "worker: waits for work and has a long title";
        let strings = [title, "SECRET=s", "OTHER=s"];
        assert_eq!(
            arguments(3, "/usr/bin/perl", &strings),
            format!("{title}\0")
        );
        // a shorter one, with zeros behind it
        let strings = ["worker", "", "", "SECRET=s"];
        assert_eq!(arguments(3, "/usr/bin/perl", &strings), "worker\0\0\0");
        // a shell, and a program that is started by another name
        let strings = ["-zsh", "A=1", "SECRET=s"];
        assert_eq!(arguments(2, "/bin/zsh", &strings), "-zsh\0A=1\0");
        let strings = ["python3", "/opt/a.py", "--b=1", "SECRET=s"];
        let found = arguments(3, "/opt/Python", &strings);
        assert_eq!(found, "python3\0/opt/a.py\0--b=1\0");
    }

    #[test]
    fn what_is_cut_or_damaged_gives_less() {
        let whole = answer(2, "/bin/a", &["a", "b"]);
        assert_eq!(parse(&whole[..whole.len() - 1]).unwrap().arguments, b"");
        assert_eq!(parse(&whole[..6]), None);
        // cut anywhere: never more than the arguments
        let whole = answer(1, "/bin/a", &["x", "SECRET=s"]);
        for size in 0..whole.len() {
            let cut = parse(&whole[..size]);
            assert!(
                cut.is_none_or(|found| found.arguments.is_empty() || found.arguments == b"x\0")
            );
        }
        for answer in [&b""[..], &[1, 0], &[0; 4], &[0; 40]] {
            assert_eq!(parse(answer), None);
        }
        assert_eq!(parse(&answer(-1, "/bin/a", &["a"])), None);
        // no zeros between the path and the first argument
        let mut other = answer(1, "/bin/a", &["SECRET=s"]);
        other[NUMBER + 7] = b'x';
        assert_eq!(parse(&other).unwrap().arguments, b"");
        assert_eq!(arguments(i32::MAX, "/bin/a", &["a", "b"]), "a\0b\0");
    }
}
