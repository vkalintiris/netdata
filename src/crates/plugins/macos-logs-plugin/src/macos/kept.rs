// SPDX-License-Identifier: GPL-3.0-or-later
//! How objects of the framework are released.

use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    ops::Deref,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

use objc2::{
    Message, ffi,
    rc::{Retained, autoreleasepool},
    runtime::AnyObject,
};
use objc2_os_log::OSLogEnumerator;

/// An object that is released in a pool: else what it leaves there would stay until the thread ends.
pub struct Kept<T: Message>(ManuallyDrop<Retained<T>>);

impl<T: Message> Kept<T> {
    pub fn new(object: Retained<T>) -> Self {
        Self(ManuallyDrop::new(object))
    }
}

impl<T: Message> Deref for Kept<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Message> Drop for Kept<T> {
    fn drop(&mut self) {
        // SAFETY: the object is not used after this.
        autoreleasepool(|_| unsafe { ManuallyDrop::drop(&mut self.0) });
    }
}

/// The system has 64 threads for the streams of a process. When they are used up, the next reading waits for ever. So from
/// the first number on no query begins, and at the second those that run read no further.
const MANY_LOST_THREADS: usize = 32;
const MOST_LOST_THREADS: usize = 56;

/// Counts the threads that could not be freed.
#[derive(Clone, Default)]
pub struct LostThreads(Arc<AtomicUsize>);

impl LostThreads {
    pub fn are_many(&self) -> bool {
        self.0.load(Relaxed) >= MANY_LOST_THREADS
    }

    pub fn check(&self) -> Result<(), String> {
        match self.0.load(Relaxed) {
            0..MOST_LOST_THREADS => Ok(()),
            _ => Err("no threads are left to read the log".to_owned()),
        }
    }
}

/// An enumerator that frees its thread.
///
/// The framework reads in a thread of its own, which waits between two entries for a semaphore that only `nextObject`
/// signals. An enumerator that is released before its end forgets that (seen on macOS 27): the thread waits for ever, and
/// keeps up to hundreds of MiB. There is no public way to end it. So this signals the semaphores after the release: the
/// thread finds its enumerator gone, and ends.
pub struct Enumerator {
    /// `None` only while it is dropped.
    object: Option<Kept<OSLogEnumerator>>,
    lost: LostThreads,
    pub is_at_end: bool,
}

/// Which of the two the thread waits for does not matter: one signal too many is never noticed.
const SEMAPHORES: [&std::ffi::CStr; 2] = [c"_pushDone", c"_handlerDone"];
const SEMAPHORE_TYPE: &std::ffi::CStr = c"@\"NSObject<OS_dispatch_semaphore>\"";

unsafe extern "C" {
    fn dispatch_semaphore_signal(semaphore: *mut c_void) -> isize;
}

impl Enumerator {
    pub fn new(object: Retained<OSLogEnumerator>, lost: LostThreads) -> Self {
        Self {
            object: Some(Kept::new(object)),
            lost,
            is_at_end: false,
        }
    }

    pub fn get(&self) -> Option<&OSLogEnumerator> {
        self.object.as_deref()
    }
}

/// The semaphores, if this version of the framework has them as it is known.
fn semaphores(object: &OSLogEnumerator) -> Option<[Retained<AnyObject>; 2]> {
    let object: &AnyObject = object;
    let semaphore = |name| {
        let variable = object.class().instance_variable(name)?;
        if variable.type_encoding() != SEMAPHORE_TYPE {
            return None;
        }
        // SAFETY: the variable belongs to the class of the object, and the system says that it is a semaphore, which is an
        // object. Retaining it makes it outlive the enumerator.
        unsafe { Retained::retain(ffi::object_getIvar(object, variable).cast_mut()) }
    };
    let [first, second] = SEMAPHORES.map(semaphore);
    Some([first?, second?])
}

impl Drop for Enumerator {
    fn drop(&mut self) {
        let Some(object) = self.object.take() else {
            return;
        };
        // The log of the own process is read without such a thread.
        let has_thread = object.class().name() == c"OSLogSystemEnumerator";
        let semaphores = semaphores(&object);
        drop(object);
        if self.is_at_end || !has_thread {
            return;
        }
        let Some(semaphores) = semaphores else {
            if self.lost.0.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(
                    "this version of the log framework is not known, its threads cannot be freed"
                );
            }
            return;
        };
        for semaphore in semaphores {
            // SAFETY: it is a semaphore, as its type says, and it is retained.
            unsafe { dispatch_semaphore_signal(Retained::as_ptr(&semaphore).cast_mut().cast()) };
        }
    }
}
