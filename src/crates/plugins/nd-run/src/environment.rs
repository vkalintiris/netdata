// SPDX-License-Identifier: GPL-3.0-or-later
//! The environment of the command. It is built from nothing; what is taken over from the caller is named here.

use std::ffi::{CString, NulError, OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

use nix::unistd::User;

/// Taken over from the caller, if it has them.
const INHERITED: [&str; 4] = ["PATH", "PWD", "TZ", "TZDIR"];

/// `NAME=value` for each variable. With `preserve`, all variables of the caller stay as they are, except those that
/// describe the account.
pub fn build(
    account: &User,
    of_caller: impl Iterator<Item = (OsString, OsString)>,
    preserve: bool,
) -> Result<Vec<CString>, NulError> {
    let name = OsStr::new(&account.name);
    let of_account = [
        ("USER", name),
        ("LOGNAME", name),
        ("HOME", account.dir.as_os_str()),
        ("SHELL", OsStr::new("/bin/sh")),
        ("LC_ALL", OsStr::new("C")),
    ];
    let of_caller: Vec<(OsString, OsString)> = of_caller.collect();
    let first = |wanted: &str| {
        let found = of_caller.iter().find(|(name, _)| name == wanted);
        found.map(|(_, value)| value.as_os_str())
    };

    let mut entries = Vec::new();
    for (name, value) in of_account {
        entries.push(entry(OsStr::new(name), value)?);
    }
    if preserve {
        for (name, value) in &of_caller {
            if of_account.iter().all(|(own, _)| name != own) {
                entries.push(entry(name, value)?);
            }
        }
    } else {
        for name in INHERITED {
            if let Some(value) = first(name) {
                entries.push(entry(OsStr::new(name), value)?);
            }
        }
    }
    match first("TMPDIR") {
        Some(_) if preserve => {} // It is there already.
        value => entries.push(entry(
            OsStr::new("TMPDIR"),
            value.unwrap_or(OsStr::new("/tmp")),
        )?),
    }
    Ok(entries)
}

fn entry(name: &OsStr, value: &OsStr) -> Result<CString, NulError> {
    CString::new([name.as_bytes(), b"=", value.as_bytes()].concat())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    const OF_ACCOUNT: [&str; 5] = [
        "USER=nd",
        "LOGNAME=nd",
        "HOME=/home/nd",
        "SHELL=/bin/sh",
        "LC_ALL=C",
    ];

    fn built(of_caller: &[(&str, &[u8])], preserve: bool) -> Vec<Vec<u8>> {
        let mut account = User::from_uid(nix::unistd::Uid::from_raw(0))
            .expect("the list of users")
            .expect("root");
        account.name = "nd".into();
        account.dir = PathBuf::from("/home/nd");
        let of_caller = of_caller
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from_vec(value.to_vec())));
        let entries = build(&account, of_caller, preserve).expect("no zero bytes");
        entries.into_iter().map(CString::into_bytes).collect()
    }

    fn with_account(rest: &[&[u8]]) -> Vec<Vec<u8>> {
        let own = OF_ACCOUNT.iter().map(|entry| entry.as_bytes().to_vec());
        own.chain(rest.iter().map(|entry| entry.to_vec())).collect()
    }

    #[test]
    fn little_is_inherited() {
        let caller: &[(&str, &[u8])] = &[
            ("TZ", b"UTC"),
            ("SECRET", b"x"),
            ("LD_PRELOAD", b"/x.so"),
            ("PATH", b"/bin"),
            ("HOME", b"/root"),
        ];
        assert_eq!(
            built(caller, false),
            with_account(&[b"PATH=/bin", b"TZ=UTC", b"TMPDIR=/tmp"])
        );
    }

    #[test]
    fn an_empty_tmpdir_is_kept() {
        assert_eq!(
            built(&[("TMPDIR", b"")], false),
            with_account(&[b"TMPDIR="])
        );
        assert_eq!(built(&[("TMPDIR", b"")], true), with_account(&[b"TMPDIR="]));
        assert_eq!(built(&[], true), with_account(&[b"TMPDIR=/tmp"]));
    }

    #[test]
    fn preserved_variables_keep_their_bytes_and_order() {
        let caller: &[(&str, &[u8])] = &[
            ("B", b"a=b\n \xff"),
            ("USER", b"root"),
            ("A", b""),
            ("USER", b"again"),
            ("USERS", b"x"),
        ];
        assert_eq!(
            built(caller, true),
            with_account(&[b"B=a=b\n \xff", b"A=", b"USERS=x", b"TMPDIR=/tmp"])
        );
    }
}
