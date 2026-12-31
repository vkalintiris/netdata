// SPDX-License-Identifier: GPL-3.0-or-later
//! The figures of the System V semaphores.

use std::io;

use super::sysctl;

/// The bit of the mode that says that an entry of the table is in use.
const SEM_ALLOC: libc::c_ushort = 0o1000;

/// An entry of the table of the kernel, `struct semid_kernel`.
#[repr(C)]
struct Entry {
    set: libc::semid_ds,
    _label: *const libc::c_void,
    _creator: *const libc::c_void,
}

sysctl::kernel_structures!(Entry);

/// The arrays of semaphores that exist, and the semaphores in them.
pub fn semaphores_used() -> io::Result<(u64, u64)> {
    let table = sysctl::table_of::<Entry>(c"kern.ipc.sema")?;
    let entries = sysctl::structures_in::<Entry>(&table);
    let used = entries.filter(|entry| entry.set.sem_perm.mode & SEM_ALLOC != 0);
    Ok(used.fold((0, 0), |(arrays, semaphores), entry| {
        (arrays + 1, semaphores + u64::from(entry.set.sem_nsems))
    }))
}

/// The most arrays of semaphores, and the most semaphores.
pub fn semaphore_limits() -> io::Result<(u64, u64)> {
    let limit = |name| sysctl::number(name).ok_or(io::ErrorKind::Unsupported);
    Ok((limit(c"kern.ipc.semmni")?, limit(c"kern.ipc.semmns")?))
}
