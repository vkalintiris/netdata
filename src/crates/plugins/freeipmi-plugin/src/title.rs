// SPDX-License-Identifier: GPL-3.0-or-later
//! Hides words of the command line, such as a password, from the process list.

use std::ffi::OsString;

/// `words` are all the words with the name of the program; `secrets` are positions after it, the first one being 0.
#[cfg(target_os = "linux")]
pub fn hide(words: &[OsString], secrets: &[usize]) -> std::io::Result<()> {
    use std::{fs, os::unix::fs::FileExt};

    if secrets.is_empty() {
        return Ok(());
    }
    // the kernel shows the memory between these two addresses of the process as its command line
    let stat = fs::read_to_string("/proc/self/stat")?;
    let arguments_start: u64 = stat
        .rsplit_once(") ")
        .and_then(|(_, fields)| fields.split(' ').nth(45))
        .and_then(|field| field.parse().ok())
        .ok_or_else(|| std::io::Error::other("no start of the arguments in /proc/self/stat"))?;
    let memory = fs::OpenOptions::new().write(true).open("/proc/self/mem")?;
    for (offset, length) in ranges(words, secrets) {
        memory.write_all_at(&vec![b'x'; length], arguments_start + offset)?;
    }
    Ok(())
}

#[cfg(target_os = "freebsd")]
pub fn hide(words: &[OsString], secrets: &[usize]) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    if secrets.is_empty() {
        return Ok(());
    }
    let shown: Vec<u8> = words
        .iter()
        .enumerate()
        .map(|(at, word)| {
            let word = word.as_bytes();
            if at > 0 && secrets.contains(&(at - 1)) {
                vec![b'x'; word.len()]
            } else {
                word.to_vec()
            }
        })
        .collect::<Vec<_>>()
        .join(&b' ');
    crate::ffi::set_process_title(&CString::new(shown).unwrap_or_default());
    Ok(())
}

/// Where the secret words are in a command line with a NUL after each word.
#[cfg(any(target_os = "linux", test))]
fn ranges(words: &[OsString], secrets: &[usize]) -> Vec<(u64, usize)> {
    let mut offset = 0;
    let mut found = Vec::new();
    for (at, word) in words.iter().enumerate() {
        if at > 0 && secrets.contains(&(at - 1)) {
            found.push((offset, word.len()));
        }
        offset += word.len() as u64 + 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_of_the_secrets() {
        let words: Vec<OsString> = ["p", "password", "secret", "5"].map(Into::into).into();
        assert_eq!(ranges(&words, &[1]), [(11, 6)]);
    }
}
