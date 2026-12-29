// SPDX-License-Identifier: GPL-3.0-or-later
//! The repair of a damaged file, by the extension `recover` of SQLite. An SQLite of the system does not have it.
use crate::{connection::File, told};

/// Puts all that can still be read into a new file, which takes the place of this one. Returns `false` when this build cannot do
/// that. The log has how it went.
#[cfg(not(feature = "recover"))]
pub(super) fn repair(file: &File) -> bool {
    let path = file.path().display();
    told::error(&format!(
        "SQL: cannot repair {path}: this Agent is built with the SQLite of the system, without its extension `recover`"
    ));
    false
}

#[cfg(feature = "recover")]
pub(super) use with_extension::repair;

#[cfg(feature = "recover")]
mod with_extension {
    use super::{File, told};
    use rusqlite::ffi;
    use std::{
        ffi::{CString, c_char, c_int},
        fs,
        path::Path,
    };

    /// A repair that runs.
    #[repr(C)]
    struct Recover([u8; 0]);

    // `sqlite3recover.h`
    unsafe extern "C" {
        fn sqlite3_recover_init(
            database: *mut ffi::sqlite3,
            name: *const c_char,
            path: *const c_char,
        ) -> *mut Recover;

        fn sqlite3_recover_run(recover: *mut Recover) -> c_int;

        fn sqlite3_recover_finish(recover: *mut Recover) -> c_int;
    }

    pub(in crate::meta) fn repair(file: &File) -> bool {
        let to = file.path().with_file_name("netdata-meta-recover.db");
        let (from, new) = (file.path().display(), to.display());
        told::info(&format!("SQL: repairing {from}"));
        if !copy(file, &to) {
            return true;
        }
        match fs::rename(&to, file.path()) {
            Ok(()) => told::info(&format!("SQL: {from} has all that could be read")),
            Err(error) => told::error(&format!("SQL: {new} cannot become {from}: {error}")),
        }
        true
    }

    /// Whether the new file is good. This one is closed then, and its log is gone.
    fn copy(file: &File, to: &Path) -> bool {
        // the log has why
        let (Ok(connection), Some(to)) = (file.open_to_repair(), text(to)) else {
            return false;
        };
        // SAFETY: the connection is open, and only this function has it. SQLite copies both texts.
        let recover =
            unsafe { sqlite3_recover_init(connection.handle(), c"main".as_ptr(), to.as_ptr()) };
        // SAFETY: SQLite made it, or it is null, which all of its functions take. Nobody uses it after the last call.
        let (run, end) = unsafe {
            (
                sqlite3_recover_run(recover),
                sqlite3_recover_finish(recover),
            )
        };
        let name = file.name();
        for (code, what) in [(run, "was not repaired in full"), (end, "was not repaired")] {
            if code != ffi::SQLITE_OK {
                let meaning = ffi::code_to_str(code);
                told::error(&format!("SQL: {name} {what}: {meaning}"));
            }
        }
        end == ffi::SQLITE_OK
    }

    fn text(path: &Path) -> Option<CString> {
        #[cfg(unix)]
        let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
        #[cfg(not(unix))]
        let bytes = path.to_str()?.as_bytes();
        CString::new(bytes).ok()
    }
}
