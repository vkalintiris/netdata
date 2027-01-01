// SPDX-License-Identifier: GPL-3.0-or-later
//! Paths of the configuration as Windows takes them. A Netdata for Windows that ran on MSYS left files of users with
//! paths like `/etc/netdata` and `/c/data`, and users may as well write those of Windows.
//!
//! The functions read no state of the system, so they are tested everywhere. `prefix` is the install directory, which
//! `/` stands for. Results have backslashes and no final one, except for the root of a drive.

use nd_text::split::{Delimiters, split};

/// The most words of a quoted list.
const LIST_WORDS_MAX: usize = 256;

/// Values of a log setting that are no files.
const LOG_KEYWORDS: [&str; 11] = [
    "none",
    "off",
    "journal",
    "syslog",
    "system",
    "stderr",
    "stdout",
    "etw",
    "wel",
    "/dev/null",
    "",
];

/// `base`, then the names below it.
fn below<'a>(base: &str, names: impl Iterator<Item = &'a str>) -> String {
    let mut path = base.trim_end_matches('\\').to_string();
    for name in names {
        path.push('\\');
        path.push_str(name);
    }
    // `C:` alone is the current directory of the drive
    if path.ends_with(':') {
        path.push('\\');
    }
    path
}

fn names(path: &str) -> impl Iterator<Item = &str> {
    path.split('\\').filter(|name| !name.is_empty())
}

/// A character of a name that Windows forbids, as MSYS stores it: `a:b` of a user is the file `a\u{f03a}b`.
fn stored(c: char) -> char {
    match c {
        '"' | '*' | ':' | '<' | '>' | '?' | '|' => {
            char::from_u32(0xf000 + u32::from(c)).unwrap_or(c)
        }
        _ => c,
    }
}

fn drive_letter(name: &str) -> Option<char> {
    let mut chars = name.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    chars.next().is_none().then(|| letter.to_ascii_uppercase())
}

/// One path of the configuration. `/d/x` is `D:\x`, `/bin` is where `/usr/bin` is, every other `/x` is below `prefix`,
/// `//server/share` is a share, and `/dev/null` the device. Paths of Windows stay what they are, `\x` of the current
/// drive included; `C:x` is `C:\x`, as MSYS has it, and not a file of the current directory.
pub(crate) fn to_windows(value: &str, prefix: &str) -> String {
    if value == "/dev/null" {
        return r"\\.\NUL".to_string();
    }
    let path = value.replace('/', "\\");
    // more than two of them are one
    if let Some(share) = path.strip_prefix(r"\\")
        && !share.starts_with('\\')
    {
        return format!(r"\\{}", share.trim_end_matches('\\'));
    }
    if let Some((drive, rest)) = path.split_once(':')
        && let Some(letter) = drive_letter(drive)
    {
        return below(&format!("{letter}:"), names(rest));
    }
    if !value.starts_with('/') {
        return match path.trim_end_matches('\\') {
            "" => path,
            relative => relative.to_string(),
        };
    }
    let path: String = path.chars().map(stored).collect();
    let mut all = names(&path).peekable();
    match all.peek().copied() {
        Some("bin") => below(prefix, ["usr"].into_iter().chain(all)),
        Some(first) => match drive_letter(first) {
            Some(letter) => below(&format!("{letter}:"), all.skip(1)),
            None => below(prefix, all),
        },
        None => below(prefix, all),
    }
}

/// The entries of a list like `PATH`, which `;` separates, or `:` where it is not that of a drive.
fn entries(list: &str) -> impl Iterator<Item = &str> {
    list.split(';').flat_map(|part| {
        let mut entries = Vec::new();
        let mut start = 0;
        for (at, _) in part.match_indices(':') {
            let before = part.get(start..at).unwrap_or_default().trim();
            let after = part.get(at + 1..).and_then(|rest| rest.chars().next());
            if drive_letter(before).is_some() && matches!(after, None | Some('\\' | '/')) {
                continue;
            }
            entries.push(before);
            start = at + 1;
        }
        entries.push(part.get(start..).unwrap_or_default().trim());
        entries.into_iter().filter(|entry| !entry.is_empty())
    })
}

/// A list like `PATH`, with the `;` of Windows.
pub(crate) fn list(value: &str, prefix: &str) -> String {
    let entries: Vec<_> = entries(value)
        .map(|entry| to_windows(entry, prefix))
        .collect();
    entries.join(";")
}

/// A list of quoted paths, as `[directories] plugins`.
pub(crate) fn quoted_list(value: &str, prefix: &str) -> String {
    let mut line = value.as_bytes().to_vec();
    let words: Vec<_> = split(&mut line, Delimiters::WindowsPaths, LIST_WORDS_MAX)
        .into_iter()
        .map(|word| format!("\"{}\"", to_windows(&String::from_utf8_lossy(word), prefix)))
        .collect();
    if words.is_empty() {
        value.to_string()
    } else {
        words.join(" ")
    }
}

/// `[options@]output` of a log: the output is a file, or a word that stays.
pub(crate) fn log_output(value: &str, prefix: &str) -> String {
    let (options, output) = match value.rsplit_once('@') {
        Some((options, output)) => (Some(options), output),
        None => (None, value),
    };
    if LOG_KEYWORDS.contains(&output) {
        return value.to_string();
    }
    let file = to_windows(output, prefix);
    match options {
        Some(options) => format!("{options}@{file}"),
        None => file,
    }
}

/// The install directory of a program: `ROOT` of `ROOT\usr\bin\netdata.exe`, else the directory of the program, as in
/// a tree of a build.
#[cfg(any(windows, test))]
pub(crate) fn install_prefix(program: &str) -> Option<String> {
    let (directory, _) = program.rsplit_once('\\')?;
    let root = directory.rsplit_once('\\').and_then(|(usr, bin)| {
        let (root, usr) = usr.rsplit_once('\\')?;
        (bin.eq_ignore_ascii_case("bin") && usr.eq_ignore_ascii_case("usr")).then_some(root)
    });
    Some(below(root.unwrap_or(directory), std::iter::empty()))
}

/// The directories of the build, which are written as on Unix, in the tree below `prefix`.
#[cfg(any(windows, test))]
pub(crate) fn build_paths(build: &crate::BuildPaths, prefix: &str) -> crate::BuildPaths {
    let below = |dir: &std::path::Path| {
        std::path::PathBuf::from(to_windows(&dir.to_string_lossy(), prefix))
    };
    crate::BuildPaths {
        config: below(&build.config),
        stock_config: below(&build.stock_config),
        stock_data: below(&build.stock_data),
        log: below(&build.log),
        web: below(&build.web),
        cache: below(&build.cache),
        varlib: below(&build.varlib),
        plugins: below(&build.plugins),
    }
}

#[cfg(test)]
mod tests;
