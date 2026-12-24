// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether the Agent of a static installation can still go on where it stopped: its state was copied, but no Agent has used
//! the copy. This is on the disk, because the system can end at any moment, and has the unit that starts that Agent.

use crate::files::{self, Places};
use std::fs;
use std::io::ErrorKind;

/// To be called before the unit goes.
pub fn note(places: &Places, unit: Option<&[u8]>) -> Result<(), String> {
    let path = places.unused_copy();
    files::write(&path, unit.unwrap_or_default()).map_err(|e| format!("{}: {e}", path.display()))
}

/// None if there is no way back. The unit is empty if there was none.
pub fn read(places: &Places) -> Option<Vec<u8>> {
    files::read(&places.unused_copy()).ok().flatten()
}

/// To be called when an Agent has started with the copy.
pub fn forget(places: &Places) -> Result<(), String> {
    let path = places.unused_copy();
    match fs::remove_file(&path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}
