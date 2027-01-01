// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Windows; `unix.rs` has the same names.

use std::borrow::Cow;
use std::ffi::OsString;

use nd_config::Config;
use netdata_health_engine::exec;

/// The script as it goes into the line. A path of MSYS is translated as one of `netdata.conf` is.
pub(crate) fn script(script: &[u8]) -> Cow<'_, [u8]> {
    let translate = |path: &str| {
        let config = Config::new();
        config.set("health", "exec", path);
        match config.lookup_path("health", "exec") {
            Some(path) => path.to_string_lossy().into_owned(),
            None => path.to_owned(),
        }
    };
    exec::script_for_windows(script, translate).into()
}

/// The line as `nd-process` gets it.
pub(crate) fn line(line: &[u8]) -> OsString {
    exec::line_for_windows(line).into()
}
