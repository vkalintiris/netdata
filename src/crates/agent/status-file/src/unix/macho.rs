// SPDX-License-Identifier: GPL-3.0-or-later
//! The list of the loaded modules, from the loader of macOS. The UUID of an image is its build id, as `dwarfdump --uuid`
//! shows it: who has the symbols of a release finds them by it.

use nd_sys::macos::images::images;

use crate::trace::Module;

/// The modules loaded now, the program first, and those of the system last. It allocates and takes the lock of the loader:
/// not for signal handlers.
pub(crate) fn modules() -> Vec<Module> {
    let images = images().into_iter().enumerate();
    images
        .map(|(at, image)| Module {
            name: match image.path.file_name() {
                Some(name) if at > 0 => name.to_string_lossy().into_owned(),
                _ => "netdata".to_owned(),
            },
            base: image.base,
            code: vec![(image.code.start, image.code.end)],
            build_id: image.uuid.map_or_else(String::new, |id| {
                id.iter().map(|byte| format!("{byte:02x}")).collect()
            }),
        })
        .collect()
}
