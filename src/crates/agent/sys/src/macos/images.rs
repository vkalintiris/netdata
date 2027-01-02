// SPDX-License-Identifier: GPL-3.0-or-later
//! The program and the libraries that are loaded, as the loader `dyld` has them. Their UUIDs tell one build from another, as
//! `dwarfdump --uuid` shows them.

// `libc` wants the crate `mach2` to be used instead, for the same declarations
#![allow(deprecated)]

use std::ffi::{CStr, OsStr};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use super::ffi::{LC_UUID, MH_DYLIB_IN_CACHE, UuidCommand};
use super::sysctl::{kernel_structures, structures_in};

kernel_structures!(
    libc::mach_header_64,
    libc::load_command,
    libc::segment_command_64,
    UuidCommand
);

/// A program or a library in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub path: PathBuf,
    /// Where it starts. An address less this one is what a trace shows.
    pub base: u64,
    /// Its code.
    pub code: Range<u64>,
    pub uuid: Option<[u8; 16]>,
    /// It is part of macOS, in the cache that all programs share: hundreds are, in every process.
    pub is_of_system: bool,
}

/// What the head of an image says: where its code is, as in the file, and its id.
fn parse(commands: &[u8]) -> (Range<u64>, Option<[u8; 16]>) {
    let (mut code, mut uuid, mut rest) = (0..0, None, commands);
    while let Some(command) = structures_in::<libc::load_command>(rest).next() {
        let size = command.cmdsize as usize;
        let Some((this, next)) = rest.split_at_checked(size).filter(|_| size > 0) else {
            break;
        };
        match command.cmd {
            libc::LC_SEGMENT_64 => {
                let segment = structures_in::<libc::segment_command_64>(this).next();
                let text = segment.filter(|s| super::sysctl::text_in(&s.segname) == b"__TEXT");
                if let Some(text) = text {
                    code = text.vmaddr..text.vmaddr.saturating_add(text.vmsize);
                }
            }
            LC_UUID => uuid = structures_in::<UuidCommand>(this).next().map(|c| c.uuid),
            _ => {}
        }
        rest = next;
    }
    (code, uuid)
}

fn image(index: u32) -> Option<Image> {
    // SAFETY: an index that is too high gives null and 0
    let (head, slide, path) = unsafe {
        (
            libc::_dyld_get_image_header(index).cast::<libc::mach_header_64>(),
            libc::_dyld_get_image_vmaddr_slide(index),
            libc::_dyld_get_image_name(index),
        )
    };
    if head.is_null() || path.is_null() {
        return None;
    }
    // SAFETY: an image that the loader has starts with its head, and after it are the commands, of as many bytes as it says.
    // The name ends in zero. Nobody here unloads libraries.
    let (base, flags, commands, path) = unsafe {
        let size = (*head).sizeofcmds as usize;
        let commands = std::slice::from_raw_parts(head.add(1).cast::<u8>(), size);
        (
            head.addr() as u64,
            (*head).flags,
            commands,
            CStr::from_ptr(path),
        )
    };
    let (code, uuid) = parse(commands);
    let slide = slide.cast_unsigned() as u64;
    Some(Image {
        path: OsStr::from_bytes(path.to_bytes()).into(),
        base,
        code: code.start.wrapping_add(slide)..code.end.wrapping_add(slide),
        uuid,
        is_of_system: flags & MH_DYLIB_IN_CACHE != 0,
    })
}

/// What is loaded now: the program, then its libraries, then those of the system. Not for a signal handler, and not while
/// another thread unloads a library.
pub fn images() -> Vec<Image> {
    // SAFETY: always safe to call
    let count = unsafe { libc::_dyld_image_count() };
    let mut images: Vec<Image> = (0..count).filter_map(image).collect();
    // the sort keeps the order otherwise, in which the program is the first
    images.sort_by_key(|image| image.is_of_system);
    images
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_is_the_first_image() {
        let images = images();
        let program = &images[0];
        let own = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert_eq!(program.path.canonicalize().unwrap(), own);
        let here = super::images as *const () as usize as u64;
        assert!(program.code.contains(&here));
        assert_eq!(program.base, program.code.start);
        assert!(!program.is_of_system && images.iter().any(|image| image.is_of_system));

        let strlen = libc::strlen as *const () as usize as u64;
        let library = images.iter().find(|image| image.code.contains(&strlen));
        assert!(library.unwrap().path.starts_with("/usr/lib"));
    }

    #[test]
    fn the_uuid_is_that_of_the_file() {
        let own = std::env::current_exe().unwrap();
        let tool = std::process::Command::new("/usr/bin/dwarfdump")
            .arg("--uuid")
            .arg(&own)
            .output();
        let Some(said) = tool.ok().filter(|tool| tool.status.success()) else {
            // says so, or fails where all is to be there
            let _ = nd_test::has("dwarfdump", false);
            return;
        };
        let said = String::from_utf8(said.stdout).unwrap().replace('-', "");
        let uuid = u128::from_be_bytes(images()[0].uuid.unwrap());
        assert!(said.contains(&format!("UUID: {uuid:032X}")), "{said}");
    }

    #[test]
    fn a_broken_head_ends_the_search() {
        assert_eq!(parse(&[]), (0..0, None));
        let uuid = |size: u32| {
            let mut command = [LC_UUID.to_ne_bytes(), size.to_ne_bytes()].concat();
            command.extend([7; 16]);
            command
        };
        assert_eq!(parse(&uuid(24)), (0..0, Some([7; 16])));
        for size in [0, 8, 25, u32::MAX] {
            assert_eq!(parse(&uuid(size)), (0..0, None), "{size}");
        }
    }
}
