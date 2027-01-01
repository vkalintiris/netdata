// SPDX-License-Identifier: GPL-3.0-or-later
//! The Bash that `alarm-notify.sh` needs on macOS: version 4 or later, where the system has 3.2. The daemon looks for
//! another one once, and starts the script with it.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The stock script of notifications. Other scripts of the user run as their first line says.
const SCRIPT: &str = "alarm-notify.sh";

/// Where package managers put a Bash. The `PATH` of a service of launchd has none of them.
const PLACES: [&str; 3] = [
    "/opt/homebrew/bin/bash",
    "/opt/local/bin/bash",
    "/usr/local/bin/bash",
];

/// Whether this script needs the newer Bash.
pub(crate) fn is_needed(script: &Path) -> bool {
    script.file_name() == Some(OsStr::new(SCRIPT))
}

/// What `accept` makes of the first `bash` that it takes: from the directories of `path`, then from the usual places.
pub(crate) fn find(path: &OsStr, accept: impl Fn(PathBuf) -> Option<PathBuf>) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("bash"))
        .chain(PLACES.map(PathBuf::from))
        .find_map(accept)
}

/// A line `exec 'SCRIPT' ...` with `bash` before the script. `None` for every other line, and for a Bash that has a
/// name which cannot be quoted.
pub(crate) fn line_with(line: &[u8], bash: &Path) -> Option<Vec<u8>> {
    const END_OF_SCRIPT: &[u8] = b"' '";
    let script = line.strip_prefix(b"exec ")?;
    let end = script
        .windows(END_OF_SCRIPT.len())
        .position(|at| at == END_OF_SCRIPT)?;
    let name = script.get(..end)?.strip_prefix(b"'")?;
    if name.rsplit(|&byte| byte == b'/').next() != Some(SCRIPT.as_bytes()) {
        return None;
    }
    let bash = bash.to_str().filter(|bash| !bash.contains('\''))?;
    Some([b"exec '", bash.as_bytes(), b"' ", script].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_stock_script_needs_it() {
        assert!(is_needed(Path::new("/usr/libexec/alarm-notify.sh")));
        assert!(!is_needed(Path::new("/etc/netdata/my-notify.sh")));
    }

    #[test]
    fn the_path_comes_before_the_usual_places() {
        let path = OsStr::new("relative:/a:/b");
        let found = find(path, |bash| bash.starts_with("/b").then_some(bash));
        assert_eq!(found, Some("/b/bash".into()));
        let found = find(path, |bash| (bash == Path::new(PLACES[0])).then_some(bash));
        assert_eq!(found, Some(PLACES[0].into()));
        assert_eq!(find(path, |bash| bash.is_relative().then_some(bash)), None);
    }

    #[test]
    fn the_line_of_the_stock_script_gets_the_shell() {
        let bash = Path::new("/new/bash");
        let line = b"exec '/p/alarm-notify.sh' 'root' 'host' >/dev/null";
        let expected = b"exec '/new/bash' '/p/alarm-notify.sh' 'root' 'host' >/dev/null";
        assert_eq!(line_with(line, bash), Some(expected.to_vec()));
        assert_eq!(line_with(b"exec '/p/other.sh' 'root'", bash), None);
        assert_eq!(line_with(b"exit 3", bash), None);
        assert_eq!(line_with(line, Path::new("/it's/bash")), None);
    }
}
