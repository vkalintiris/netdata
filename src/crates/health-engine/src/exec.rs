// SPDX-License-Identifier: GPL-3.0-or-later
//! Paths and the notification script on Windows. Nothing here asks the system, so its tests run everywhere.
//!
//! Paths have slashes, which Windows takes as well: scripts write the source of an alert into JSON as it is, where a backslash
//! would break the message, and a shell looks for a name without `/` in its `PATH`.

/// What no shell of Unix can run, or only with arguments that it changes. `nd-process` starts these without one.
const OF_WINDOWS: [&str; 5] = ["exe", "com", "ps1", "bat", "cmd"];

pub fn with_slashes(path: &str) -> String {
    path.replace('\\', "/")
}

/// Whether a script or program needs a shell of Unix.
pub fn needs_shell(exec: &str) -> bool {
    let extension = exec.rsplit_once('.').map_or("", |(_, extension)| extension);
    !OF_WINDOWS
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
}

/// `exec` of a rule as it goes into the line. The shell finds `/c/x` and `/etc/x` itself; for what starts without it,
/// `translate` turns them into paths of Windows.
pub fn script(exec: &[u8], translate: impl FnOnce(&str) -> String) -> Vec<u8> {
    let exec = with_slashes(&String::from_utf8_lossy(exec));
    match exec.starts_with('/') && !needs_shell(&exec) {
        true => with_slashes(&translate(&exec)).into_bytes(),
        false => exec.into_bytes(),
    }
}

/// The line without its redirection, for which it would need a shell. What a script prints is discarded anyway.
pub fn line(line: &[u8]) -> String {
    let line = line.strip_suffix(b" >/dev/null").unwrap_or(line);
    String::from_utf8_lossy(line).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_each_form_of_exec_becomes() {
        let cases = [
            // by the shell
            (
                r"C:\Netdata\usr\libexec\alarm-notify.sh",
                "C:/Netdata/usr/libexec/alarm-notify.sh",
            ),
            (r"C:\My Scripts\notify", "C:/My Scripts/notify"),
            ("/c/scripts/notify.sh", "/c/scripts/notify.sh"),
            ("/etc/netdata/notify", "/etc/netdata/notify"),
            ("notify.sh", "notify.sh"),
            // by themselves, or by PowerShell and cmd.exe
            (r"C:\My Scripts\notify.ps1", "C:/My Scripts/notify.ps1"),
            (r"\\server\share\notify.EXE", "D:/notify.EXE"),
            ("notify.exe", "notify.exe"),
            ("/d/notify.bat", "D:/notify.bat"),
        ];
        for (exec, expected) in cases {
            let translate = |path: &str| match path.rsplit_once('/') {
                Some((_, name)) => format!(r"D:\{name}"),
                None => panic!("{path} needs no translation"),
            };
            let script = script(exec.as_bytes(), translate);
            assert_eq!(String::from_utf8_lossy(&script), expected, "{exec}");
        }
    }

    #[test]
    fn the_line_has_no_redirection() {
        assert_eq!(
            line(b"exec 'a' '>/dev/null' >/dev/null"),
            "exec 'a' '>/dev/null'"
        );
    }
}
