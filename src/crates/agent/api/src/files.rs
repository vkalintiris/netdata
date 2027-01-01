// SPDX-License-Identifier: GPL-3.0-or-later
//! The small private files of the API. Some of them give rights to who can write them, such as
//! the tokens, so their directories are not writable for the group.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

pub(crate) fn ensure_dir(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    nd_files::create_private_dir(path, 0o750)
}

/// Reads a regular file of at most `max` bytes.
pub(crate) fn read(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    // a FIFO must not block the open
    let file = nd_files::open_regular(path, File::options().read(true), nd_files::Links::Followed)?;
    let mut data = Vec::new();
    file.take(max + 1).read_to_end(&mut data)?;
    if data.len() as u64 > max {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "the file is too large",
        ));
    }
    Ok(data)
}
