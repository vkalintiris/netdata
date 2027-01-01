// SPDX-License-Identifier: GPL-3.0-or-later
//! The services of the machine.

use std::io;
use std::ptr;

use windows_sys::Win32::Foundation::ERROR_MORE_DATA;
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ENUM_SERVICE_STATUS_PROCESSW, EnumServicesStatusExW, OpenSCManagerW,
    SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE,
    SERVICE_CONTINUE_PENDING, SERVICE_PAUSE_PENDING, SERVICE_PAUSED, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATE_ALL, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_WIN32,
};

use super::text::from_pointer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceState {
    Stopped,
    StartPending,
    StopPending,
    Running,
    ContinuePending,
    PausePending,
    Paused,
    /// None of those that Windows has today.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// The name for programs, as `W32Time`.
    pub name: String,
    /// The name for people, in the language of the machine.
    pub display_name: String,
    pub state: ServiceState,
    /// The process that it runs in, which it can share with others. 0 when it does not run.
    pub process: u32,
}

/// The program that manages the services.
struct Manager(SC_HANDLE);

impl Drop for Manager {
    fn drop(&mut self) {
        // SAFETY: the handle is open, and only this has it
        unsafe { CloseServiceHandle(self.0) };
    }
}

/// All services, running or not, but no drivers.
pub fn services() -> io::Result<Vec<Service>> {
    // SAFETY: null is this machine and its usual database
    let manager = unsafe {
        OpenSCManagerW(
            ptr::null(),
            ptr::null(),
            SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE,
        )
    };
    if manager.is_null() {
        return Err(io::Error::last_os_error());
    }
    let manager = Manager(manager);

    // Windows takes no larger one; what does not fit comes with the next call. Its numbers are aligned for the entries.
    let mut buffer = vec![0u64; (256 << 10) / size_of::<u64>()];
    let mut services = Vec::new();
    let mut next = 0;
    loop {
        let (mut needed, mut count) = (0, 0);
        // SAFETY: the manager is open, and the buffer has the size that is given
        let result = unsafe {
            EnumServicesStatusExW(
                manager.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                buffer.as_mut_ptr().cast(),
                size_of_val(buffer.as_slice()) as u32,
                &raw mut needed,
                &raw mut count,
                &raw mut next,
                ptr::null(),
            )
        };
        let error = io::Error::last_os_error();
        let more = result == 0 && error.raw_os_error() == Some(ERROR_MORE_DATA.cast_signed());
        if result == 0 && !(more && count > 0) {
            return Err(error);
        }
        let first = buffer.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>();
        // SAFETY: the call wrote `count` entries at the start of the buffer, which is aligned for them
        let entries = unsafe { std::slice::from_raw_parts(first, count as usize) };
        // SAFETY: the texts of the entries are in the buffer, and end in zero
        services.extend(entries.iter().map(|entry| unsafe { service(entry) }));
        if !more {
            return Ok(services);
        }
    }
}

/// # Safety
///
/// The texts of the entry are still there.
unsafe fn service(entry: &ENUM_SERVICE_STATUS_PROCESSW) -> Service {
    let status = &entry.ServiceStatusProcess;
    // SAFETY: the caller vouches for both
    let (name, display_name) = unsafe {
        (
            from_pointer(entry.lpServiceName),
            from_pointer(entry.lpDisplayName),
        )
    };
    Service {
        name,
        display_name,
        state: match status.dwCurrentState {
            SERVICE_STOPPED => ServiceState::Stopped,
            SERVICE_START_PENDING => ServiceState::StartPending,
            SERVICE_STOP_PENDING => ServiceState::StopPending,
            SERVICE_RUNNING => ServiceState::Running,
            SERVICE_CONTINUE_PENDING => ServiceState::ContinuePending,
            SERVICE_PAUSE_PENDING => ServiceState::PausePending,
            SERVICE_PAUSED => ServiceState::Paused,
            _ => ServiceState::Unknown,
        },
        process: status.dwProcessId,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_that_always_runs() {
        let services = services().unwrap();
        // the performance of remote calls depends on it, and nobody can stop it
        let calls = services.iter().find(|service| service.name == "RpcSs");
        let calls = calls.unwrap();
        assert_eq!(calls.state, ServiceState::Running);
        assert!(calls.process > 0 && !calls.display_name.is_empty());
        let mut names: Vec<_> = services.iter().map(|service| &service.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), services.len());
    }
}
