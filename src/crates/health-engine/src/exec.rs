// SPDX-License-Identifier: GPL-3.0-or-later
//! Paths and the notification script on Windows. Nothing here asks the system, so its tests run everywhere.
//!
//! Paths have slashes, which Windows takes as well: scripts write the source of an alert into JSON as it is, where a backslash
//! would break the message.

pub fn with_slashes(path: &str) -> String {
    path.replace('\\', "/")
}

/// `exec` of a rule as it goes into the line. `translate` turns `/c/x` and `/etc/x` into paths of Windows.
pub fn script(exec: &[u8], translate: impl FnOnce(&str) -> String) -> Vec<u8> {
    let exec = with_slashes(&String::from_utf8_lossy(exec));
    let script = match exec.starts_with('/') {
        true => with_slashes(&translate(&exec)),
        false => exec,
    };
    script.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_each_form_of_exec_becomes() {
        let cases = [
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
}
