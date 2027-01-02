// SPDX-License-Identifier: GPL-3.0-or-later
//! The `.exe` that a user has as notification script, for `tests/windows_scripts.rs`: it writes the arguments and one
//! variable of the environment into the file that `NOTIFY_OUT` names, and ends with 3.

fn main() -> std::io::Result<()> {
    let mut all: Vec<String> = std::env::args().skip(1).collect();
    all.push(std::env::var("NETDATA_TEST_WORD").unwrap_or_default());
    let Some(out) = std::env::var_os("NOTIFY_OUT") else {
        return Err(std::io::ErrorKind::NotFound.into());
    };
    std::fs::write(out, all.join("\0"))?;
    std::process::exit(3)
}
