// SPDX-License-Identifier: GPL-3.0-or-later
//! The notification script and its line, as `nd-process` has to get them on Windows. It needs no Windows, so its tests run
//! everywhere. There a program or script of Windows starts by itself, and everything else by the bash of the installation.

/// The extensions that start without a shell.
const OF_WINDOWS: [&str; 5] = ["exe", "com", "ps1", "bat", "cmd"];

/// `exec` of a rule, or `script to execute on alarm`, as it goes into the line. `translate` turns a path of MSYS
/// (`/c/x`, `/etc/x`) into one of Windows. The shell understands those itself, but looks for a name without `/` in its
/// `PATH`, so a script of the shell gets no backslashes.
pub fn script_for_windows(exec: &[u8], translate: impl FnOnce(&str) -> String) -> Vec<u8> {
    let extension = exec.rsplit(|c| *c == b'.').next().unwrap_or_default();
    let is_of_windows = OF_WINDOWS
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known.as_bytes()));
    if !is_of_windows {
        let slash = |c: &u8| if *c == b'\\' { b'/' } else { *c };
        return exec.iter().map(slash).collect();
    }
    match std::str::from_utf8(exec) {
        Ok(path) if path.starts_with('/') => translate(path).into_bytes(),
        _ => exec.to_vec(),
    }
}

/// The line without its redirection, which only a shell understands: on Windows the output of a script is discarded
/// anyway.
pub fn line_for_windows(line: &[u8]) -> String {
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
            (
                "/usr/libexec/netdata/plugins.d/alarm-notify.sh",
                "/usr/libexec/netdata/plugins.d/alarm-notify.sh",
            ),
            ("/c/scripts/notify.sh", "/c/scripts/notify.sh"),
            ("notify.sh", "notify.sh"),
            // by themselves, or by PowerShell and cmd.exe
            (r"C:\My Scripts\notify.ps1", r"C:\My Scripts\notify.ps1"),
            (r"C:\x\notify.BAT", r"C:\x\notify.BAT"),
            (r"C:\x\notify.cmd", r"C:\x\notify.cmd"),
            ("C:/x/notify.exe", "C:/x/notify.exe"),
            (r"\\server\share\notify.exe", r"\\server\share\notify.exe"),
            ("notify.exe", "notify.exe"),
            ("/c/x/notify.ps1", "translated /c/x/notify.ps1"),
            (
                "/etc/netdata/notify.exe",
                "translated /etc/netdata/notify.exe",
            ),
        ];
        for (exec, expected) in cases {
            let translate = |path: &str| format!("translated {path}");
            let script = script_for_windows(exec.as_bytes(), translate);
            assert_eq!(String::from_utf8_lossy(&script), expected, "{exec}");
        }
    }

    #[test]
    fn the_line_has_no_redirection() {
        assert_eq!(
            line_for_windows(b"exec 'a' '>/dev/null' >/dev/null"),
            "exec 'a' '>/dev/null'"
        );
    }
}
