// SPDX-License-Identifier: GPL-3.0-or-later
//! Gives up everything the reader does not need, before it sees untrusted bytes.
//!
//! The `unsafe` here is for system calls without a safe wrapper: closing descriptors that this
//! process does not own, and `_exit`, which leaves without the clean-up calls that the filter
//! would kill.

use std::collections::BTreeMap;

use rustix::process::{Resource, Rlimit, Signal};
use rustix::thread::{CapabilitySet, CapabilitySets, Gid, Uid};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule,
};

/// Standard input, output, error, and the one file of the request at hand.
const MAX_OPEN_FILES: u64 = 4;

pub fn enter() -> Result<(), ()> {
    close_inherited();
    // started through a descriptor, the process is otherwise named after its number
    rustix::thread::set_name(c"apps-jvm-reader").map_err(drop)?;
    drop_privileges()?;
    rustix::thread::set_no_new_privs(true).map_err(drop)?;
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
        .map_err(drop)?;
    // after the change of user, which clears it
    rustix::process::set_parent_process_death_signal(Some(Signal::KILL)).map_err(drop)?;
    rustix::process::chdir("/").map_err(drop)?;
    limit(Resource::Core, 0)?;
    // a reader that kept a file by mistake cannot be given another one
    limit(Resource::Nofile, MAX_OPEN_FILES)?;
    filter_system_calls()
}

fn limit(resource: Resource, value: u64) -> Result<(), ()> {
    let limit = Rlimit {
        current: Some(value),
        maximum: Some(value),
    };
    rustix::process::setrlimit(resource, limit).map_err(drop)
}

/// apps.plugin may have inherited descriptors that are not marked to close on exec.
fn close_inherited() {
    // SAFETY: nothing in this process owns a descriptor above the standard three yet.
    let ranged = unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) };
    if ranged == 0 {
        return;
    }
    // a kernel before 5.9
    let limit = rustix::process::getrlimit(Resource::Nofile).current;
    for fd in 3..limit.unwrap_or(u64::MAX).min(1 << 16) {
        // SAFETY: as above.
        unsafe { libc::close(fd as libc::c_int) };
    }
}

/// A setuid apps.plugin starts this program as root in effect: go back to the real user. A plugin
/// with file capabilities passes none of them on, but whatever is there is dropped.
fn drop_privileges() -> Result<(), ()> {
    let (uid, gid) = (rustix::process::getuid(), rustix::process::getgid());
    if uid.is_root() || gid.is_root() {
        return Err(());
    }
    if rustix::process::geteuid().is_root() {
        rustix::thread::set_thread_groups(&[]).map_err(drop)?;
    }
    let (uid, gid) = (Uid::from_raw(uid.as_raw()), Gid::from_raw(gid.as_raw()));
    rustix::thread::set_thread_res_gid(gid, gid, gid).map_err(drop)?;
    rustix::thread::set_thread_res_uid(uid, uid, uid).map_err(drop)?;
    let none = CapabilitySets {
        effective: CapabilitySet::empty(),
        permitted: CapabilitySet::empty(),
        inheritable: CapabilitySet::empty(),
    };
    rustix::thread::set_capabilities(None, none).map_err(drop)
}

/// Any system call but these kills the process.
fn filter_system_calls() -> Result<(), ()> {
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = [
        libc::SYS_recvmsg,
        libc::SYS_sendto,
        libc::SYS_pread64,
        libc::SYS_close,
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_rt_sigreturn,
        // a read that was stopped by a signal resumes through this
        libc::SYS_restart_syscall,
    ]
    .into_iter()
    .map(|call| (call, Vec::new()))
    .collect();
    // debug builds of the standard library check a descriptor before they close it
    let get_flags = SeccompCondition::new(
        1,
        SeccompCmpArgLen::Dword,
        SeccompCmpOp::Eq,
        libc::F_GETFD as u64,
    )
    .map_err(drop)?;
    let rule = SeccompRule::new(vec![get_flags]).map_err(drop)?;
    rules.insert(libc::SYS_fcntl, vec![rule]);

    let arch = std::env::consts::ARCH.try_into().map_err(drop)?;
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::KillProcess,
        SeccompAction::Allow,
        arch,
    )
    .map_err(drop)?;
    let program: BpfProgram = filter.try_into().map_err(drop)?;
    seccompiler::apply_filter(&program).map_err(drop)?;
    // Kept for the life of the process: musl gives freed memory back with munmap, which the filter
    // kills. From here on nothing may use the heap.
    std::mem::forget(program);
    Ok(())
}

pub fn exit(code: i32) -> ! {
    // SAFETY: ends the process; nothing here needs to be flushed or dropped.
    unsafe { libc::_exit(code) }
}
