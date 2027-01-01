// SPDX-License-Identifier: GPL-3.0-or-later
//! What the server decides for Windows without asking it, so that its tests run everywhere.

use std::io;
use std::time::{Duration, Instant};

/// Between two attempts to bind.
const PAUSE: Duration = Duration::from_millis(250);

/// Runs `bind` again while it says that the address is taken, until `until`.
pub(crate) fn retry_while_taken(
    until: Instant,
    mut pause: impl FnMut(Duration),
    mut bind: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let from = Instant::now();
    loop {
        let Err(error) = bind() else {
            return Ok(());
        };
        // `PermissionDenied`: another socket that keeps the port for itself, or a range that the system reserved
        let taken = matches!(
            error.kind(),
            io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
        );
        if !taken {
            return Err(error);
        }
        if Instant::now() >= until {
            let waited = from.elapsed().as_secs();
            let message = format!(
                "the port is still taken after {waited} s, another Netdata or program may listen there: {error}"
            );
            return Err(io::Error::new(error.kind(), message));
        }
        pause(PAUSE);
    }
}

/// Whether the path, relative and with `/`, names in Windows what it names in other systems: no device such as `con` or
/// `nul.txt`, no name whose final dots Windows drops, no drive, no stream of a file and no `\`.
pub(crate) fn names_a_file(path: &str) -> bool {
    !path.contains(['\\', ':'])
        && path.split('/').all(|name| {
            let dropped = name.ends_with(['.', ' ']) && name != ".";
            !dropped && !is_device(name)
        })
}

fn is_device(name: &str) -> bool {
    // an extension or spaces before it do not make it a file
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let is = |device: &str| stem.eq_ignore_ascii_case(device);
    let numbered = stem.len() == 4
        && stem.get(..3).is_some_and(|port| {
            port.eq_ignore_ascii_case("com") || port.eq_ignore_ascii_case("lpt")
        })
        && stem.ends_with(|last: char| last.is_ascii_digit());
    numbered
        || ["con", "prn", "aux", "nul", "conin$", "conout$"]
            .iter()
            .any(|d| is(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_windows_reads_differently() {
        for name in [
            "",
            "index.html",
            "v3/static/js/main.1a.js",
            "a//b",
            "a/./b",
            "console.js",
            "com10",
            "nullable",
            ".well-known/x",
            "lpt.txt",
        ] {
            assert!(names_a_file(name), "{name}");
        }
        for name in [
            "con",
            "CON",
            "a/nul",
            "nul.txt",
            "aux/x",
            "Prn.tar.gz",
            "com1",
            "lpt9.js",
            "conin$",
            "con .x",
            "index.html.",
            "a./b",
            "a /b",
            "c:/windows/win.ini",
            "c:x",
            "a\\..\\b",
            "index.html::$DATA",
            "file:stream",
        ] {
            assert!(!names_a_file(name), "{name}");
        }
    }

    #[test]
    fn a_taken_address_is_tried_again_for_a_while() {
        let later = Instant::now() + Duration::from_secs(60);
        let fails = |kind| move || Err(io::Error::from(kind));

        let mut attempts = 0;
        let result = retry_while_taken(
            later,
            |_| {},
            || {
                attempts += 1;
                match attempts {
                    1 => Err(io::ErrorKind::AddrInUse.into()),
                    2 => Err(io::ErrorKind::PermissionDenied.into()),
                    _ => Ok(()),
                }
            },
        );
        assert!(result.is_ok() && attempts == 3);

        let mut pauses = 0;
        let now = Instant::now();
        let error =
            retry_while_taken(now, |_| pauses += 1, fails(io::ErrorKind::AddrInUse)).unwrap_err();
        assert_eq!((error.kind(), pauses), (io::ErrorKind::AddrInUse, 0));
        assert!(error.to_string().contains("still taken"));

        let other = retry_while_taken(
            later,
            |_| pauses += 1,
            fails(io::ErrorKind::AddrNotAvailable),
        );
        assert_eq!(
            (other.unwrap_err().kind(), pauses),
            (io::ErrorKind::AddrNotAvailable, 0)
        );
    }
}
