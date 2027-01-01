// SPDX-License-Identifier: GPL-3.0-or-later
//! The registry of IOKit, where drivers tell of devices and their counters: to find entries and to read their properties. All
//! collectors that ask IOKit use this. An [`Entry`] is released when it is dropped.
//!
//! ```no_run
//! # fn main() -> std::io::Result<()> {
//! use nd_sys::macos::iokit;
//!
//! for driver in iokit::services(c"IOBlockStorageDriver")? {
//!     let Some(statistics) = driver.property("Statistics") else { continue };
//!     let read = statistics.table().and_then(|table| table.unsigned("Bytes (Read)"));
//!     let disk = driver.children()?.into_iter().find(|child| child.is_a(c"IOMedia"));
//!     println!("{:?} {read:?}", disk.and_then(|disk| disk.name()));
//! }
//! # Ok(())
//! # }
//! ```
//!
//! IOKit may not be used in a child after a `fork` without `exec`.

use std::ffi::{CStr, c_char};
use std::{io, ptr};

use objc2_core_foundation::{CFDictionary, CFMutableDictionary, CFRetained, CFString};
use objc2_io_kit as sys;

use super::cf::{Table, Value};

/// The tree in which a driver is the parent of what it drives.
const SERVICE_PLANE: &CStr = c"IOService";
/// The port of the registry: 0 stands for the usual one.
const MAIN_PORT: libc::mach_port_t = 0;
/// How often a list is read again that changes meanwhile.
const TRIES: usize = 5;

/// The size of a name, `io_name_t`, and of a path, `io_string_t`.
const NAME_SIZE: usize = 128;
const PATH_SIZE: usize = 512;

/// A handle of the kernel that is ours, never 0.
struct Handle(sys::io_object_t);

impl Handle {
    /// Takes over a handle that a call gave to us.
    fn new(object: sys::io_object_t) -> Option<Self> {
        (object != sys::IO_OBJECT_NULL).then_some(Self(object))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        sys::IOObjectRelease(self.0);
    }
}

/// An entry of the registry: a device, its driver, or a part of it.
pub struct Entry(Handle);

pub(super) fn check(result: libc::kern_return_t) -> io::Result<()> {
    match result {
        sys::kIOReturnSuccess => Ok(()),
        error => Err(io::Error::other(format!(
            "IOKit gives the error {error:#x}"
        ))),
    }
}

/// A text in an array of the size that IOKit wants. What is too long is cut, and then names nothing.
fn fixed<const SIZE: usize>(text: &[u8]) -> [c_char; SIZE] {
    let mut array = [0; SIZE];
    // the last one stays zero
    for (to, from) in array.iter_mut().take(SIZE - 1).zip(text) {
        *to = from.cast_signed();
    }
    array
}

/// The entries of a list, read again when the registry changed meanwhile.
fn entries_of(list: &Handle) -> io::Result<Vec<Entry>> {
    for _ in 0..TRIES {
        let next = || Handle::new(sys::IOIteratorNext(list.0)).map(Entry);
        let entries: Vec<Entry> = std::iter::from_fn(next).collect();
        if sys::IOIteratorIsValid(list.0) {
            return Ok(entries);
        }
        sys::IOIteratorReset(list.0);
    }
    Err(io::Error::other(
        "the registry of IOKit changes all the time",
    ))
}

/// All services of a class, and of the classes that are made from it. None is no error.
pub fn services(class: &CStr) -> io::Result<Vec<Entry>> {
    // SAFETY: the name ends in zero
    let wanted = unsafe { sys::IOServiceMatching(class.as_ptr()) };
    let wanted = wanted.ok_or(io::ErrorKind::OutOfMemory)?;
    // SAFETY: a mutable dictionary is a dictionary
    let wanted: CFRetained<CFDictionary> = unsafe { CFRetained::cast_unchecked(wanted) };
    let mut list = 0;
    // SAFETY: the description is one that IOKit made, and the call takes it over; there is a place for the handle
    check(unsafe { sys::IOServiceGetMatchingServices(MAIN_PORT, Some(wanted), &raw mut list) })?;
    Handle::new(list).map_or(Ok(Vec::new()), |list| entries_of(&list))
}

/// The entry at a path that begins with the name of a tree, such as `IODeviceTree:/product`.
pub fn entry(path: &str) -> Option<Entry> {
    let mut path = fixed::<PATH_SIZE>(path.as_bytes());
    // SAFETY: the path has the size that the call wants, and a zero at the end
    let found = unsafe { sys::IORegistryEntryFromPath(MAIN_PORT, &raw mut path) };
    Handle::new(found).map(Entry)
}

impl Entry {
    pub(super) fn object(&self) -> sys::io_object_t {
        self.0.0
    }

    /// The entries below this one that are driven by it.
    pub fn children(&self) -> io::Result<Vec<Entry>> {
        let mut plane = fixed::<NAME_SIZE>(SERVICE_PLANE.to_bytes());
        let mut list = 0;
        // SAFETY: the name has the size that the call wants, and there is a place for the handle
        check(unsafe {
            sys::IORegistryEntryGetChildIterator(self.object(), &raw mut plane, &raw mut list)
        })?;
        Handle::new(list).map_or(Ok(Vec::new()), |list| entries_of(&list))
    }

    /// The entry that drives this one. `None` at the root, and when this one is gone.
    pub fn parent(&self) -> Option<Entry> {
        let mut plane = fixed::<NAME_SIZE>(SERVICE_PLANE.to_bytes());
        let mut parent = 0;
        // SAFETY: as for the children
        let result = unsafe {
            sys::IORegistryEntryGetParentEntry(self.object(), &raw mut plane, &raw mut parent)
        };
        check(result).ok()?;
        Handle::new(parent).map(Entry)
    }

    /// The nearest entry above this one that is of a class.
    pub fn ancestor(&self, class: &CStr) -> Option<Entry> {
        std::iter::successors(self.parent(), Entry::parent).find(|entry| entry.is_a(class))
    }

    /// Whether it is of a class, or of one that is made from it.
    pub fn is_a(&self, class: &CStr) -> bool {
        let mut class = fixed::<NAME_SIZE>(class.to_bytes());
        // SAFETY: the name has the size that the call wants
        unsafe { sys::IOObjectConformsTo(self.object(), &raw mut class) }
    }

    /// The name of its class.
    pub fn class(&self) -> Option<String> {
        Some(sys::IOObjectCopyClass(self.object())?.to_string())
    }

    pub fn name(&self) -> Option<String> {
        let mut name = [0; NAME_SIZE];
        // SAFETY: there is room for a name of the longest kind
        check(unsafe { sys::IORegistryEntryGetName(self.object(), &raw mut name) }).ok()?;
        let name = super::sysctl::text_in(&name);
        Some(String::from_utf8_lossy(&name).into_owned())
    }

    /// A number that no other entry has until the next boot, also not when this one is gone.
    pub fn id(&self) -> Option<u64> {
        let mut id = 0;
        // SAFETY: there is a place for the number
        check(unsafe { sys::IORegistryEntryGetRegistryEntryID(self.object(), &raw mut id) })
            .ok()?;
        Some(id)
    }

    /// One property. `None` when there is none of this name, or the entry is gone.
    pub fn property(&self, name: &str) -> Option<Value> {
        let name = CFString::from_str(name);
        // SAFETY: the handle is one of an entry; there are no options
        let found =
            unsafe { sys::IORegistryEntryCreateCFProperty(self.object(), Some(&name), None, 0) };
        Value::of(&*found?)
    }

    /// All properties at one moment. An entry can have hundreds: for one or two [`Self::property`] is less work.
    pub fn properties(&self) -> io::Result<Table> {
        let mut table: *mut CFMutableDictionary = ptr::null_mut();
        // SAFETY: there is a place for the table, which is ours when the call succeeds
        check(unsafe {
            sys::IORegistryEntryCreateCFProperties(self.object(), &raw mut table, None, 0)
        })?;
        let table = ptr::NonNull::new(table).ok_or(io::ErrorKind::InvalidData)?;
        // SAFETY: as above, and a mutable dictionary is a dictionary
        let table: CFRetained<CFDictionary> = unsafe { CFRetained::from_raw(table.cast()) };
        Table::of(&table).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLATFORM: &CStr = c"IOPlatformExpertDevice";

    #[test]
    fn the_registry_is_walked() {
        let found = services(PLATFORM).unwrap();
        let [platform] = &found[..] else {
            panic!("{} entries", found.len());
        };
        assert!(platform.is_a(PLATFORM) && platform.is_a(c"IOService"));
        assert!(!platform.is_a(c"IOMedia"));
        assert!(platform.class().is_some() && platform.name().is_some());

        let child = &platform.children().unwrap()[0];
        assert_eq!(child.parent().unwrap().id(), platform.id());
        assert_eq!(child.ancestor(PLATFORM).unwrap().id(), platform.id());
        assert_ne!(child.id(), platform.id());
        assert!(child.ancestor(c"IOMedia").is_none());

        let all = platform.properties().unwrap();
        assert_eq!(all.text("manufacturer"), Some("Apple Inc."));
        assert_eq!(
            platform.property("manufacturer").as_ref(),
            all.get("manufacturer")
        );
        assert_eq!(platform.property("no such property"), None);
    }

    #[test]
    fn what_is_not_there_is_not_found() {
        assert!(services(c"NoSuchClass").unwrap().is_empty());
        assert!(entry("IODeviceTree:/no/such/entry").is_none());
        assert!(entry(&"x".repeat(1000)).is_none());
        assert!(entry("IODeviceTree:/chosen").is_some());
    }

    unsafe extern "C" {
        /// `mach/mach_port.h`.
        fn mach_port_get_refs(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
            right: libc::c_uint,
            count: *mut libc::c_uint,
        ) -> libc::c_int;
    }

    #[allow(deprecated)]
    fn rights_to(entry: &Entry) -> u32 {
        const MACH_PORT_RIGHT_SEND: libc::c_uint = 0;
        let mut count = 0;
        let task = unsafe { libc::mach_task_self() };
        let result =
            unsafe { mach_port_get_refs(task, entry.object(), MACH_PORT_RIGHT_SEND, &mut count) };
        assert_eq!(result, libc::KERN_SUCCESS);
        count
    }

    #[test]
    fn nothing_is_left_after_many_rounds() {
        crate::macos::alone(
            "macos::iokit::tests::nothing_is_left_after_many_rounds",
            || {
                let platform = &services(PLATFORM).unwrap()[0];
                let used = || crate::anonymous_memory().unwrap();
                let round = || {
                    let found = &services(PLATFORM).unwrap()[0];
                    assert!(found.properties().is_ok() && found.property("manufacturer").is_some());
                    let child = &found.children().unwrap()[0];
                    assert!(child.parent().is_some() && found.class().is_some());
                };
                (0..100).for_each(|_| round());
                let (before, rights) = (used(), rights_to(platform));
                (0..10_000).for_each(|_| round());
                // each round had three handles of this entry
                assert_eq!(rights_to(platform), rights);
                let more = used().saturating_sub(before);
                // a table that stays each time would be 20 MB and more
                assert!(more < 1 << 20, "{more} bytes more");
            },
        );
    }
}
