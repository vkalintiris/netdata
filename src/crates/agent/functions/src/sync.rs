// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Every critical section of this crate leaves its data consistent, so a panic elsewhere must not end Functions.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
