// SPDX-License-Identifier: GPL-3.0-or-later
//! The service: what Windows asks of it, and what it is told. See [`crate::progress`] for the states.
//!
//! The installer makes it, with its account, its start at boot, and its recovery: Windows starts it again when the process
//! is gone without the last report, and when that has an error.

use std::ffi::{OsStr, OsString};
use std::process::ExitCode;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use nd_status_file::ExitReason;
use windows_service::service::{
    Service, ServiceAccess, ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState,
    ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};
use windows_sys::Win32::Foundation::ERROR_PROCESS_ABORTED;
use windows_sys::Win32::System::Services::{
    QueryServiceConfig2W, SERVICE_CONFIG_PRESHUTDOWN_INFO, SERVICE_PRESHUTDOWN_INFO,
};

use super::{own_arguments, requests};
use crate::progress::{Progress, Report, State};
use crate::shutdown::DEADLINE;

/// For the dispatcher, which does not look at the name of a service that has its process for itself.
const NAME: &str = "Netdata";
/// What services get when the machine goes down, if nobody set more.
const PRESHUTDOWN: Duration = Duration::from_secs(10);
/// As [`PRESHUTDOWN`], for services that were not asked before.
const SHUTDOWN: Duration = Duration::from_secs(5);

struct Running {
    handle: ServiceStatusHandle,
    progress: Mutex<Progress>,
    /// The time to stop when the machine goes down.
    preshutdown: Duration,
}

// Windows calls the two functions below without an argument of ours, so these are global
static PROGRAM: OnceLock<fn(Vec<OsString>) -> u8> = OnceLock::new();
static RUNNING: OnceLock<Running> = OnceLock::new();

/// Runs the program, which gets its arguments: as the service, or in the console when no service manager started it.
pub fn main(run: fn(Vec<OsString>) -> u8) -> ExitCode {
    let _ = PROGRAM.set(run);
    match service_dispatcher::start(NAME, service_main) {
        // the service has stopped, and has said how
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => run(own_arguments()).into(),
    }
}

define_windows_service!(service_main, serve);

/// The thread of the service. `given` is its name, and the arguments of who started it by hand.
fn serve(given: Vec<OsString>) {
    let Some(run) = PROGRAM.get() else {
        return;
    };
    let mut given = given.into_iter();
    let name = given.next().unwrap_or_else(|| NAME.into());
    let registered = service_control_handler::register(&name, on_control);
    let begun = registered.and_then(|handle| {
        let preshutdown = preshutdown_timeout(&name).unwrap_or(PRESHUTDOWN);
        let (progress, first) = Progress::begin();
        let running = RUNNING.get_or_init(|| Running {
            handle,
            progress: Mutex::new(progress),
            preshutdown,
        });
        send(running, first)
    });
    let code = run(own_arguments().into_iter().chain(given).collect());
    if let Err(e) = begun {
        tracing::error!("The service manager did not take the first report of this service: {e}");
    }
    nd_log::flush();
    stopped(if code == 0 { 0 } else { ERROR_PROCESS_ABORTED });
}

/// Whether the service manager started this process.
pub(super) fn is_service() -> bool {
    RUNNING.get().is_some()
}

/// Every request of Windows, on the thread of the dispatcher, which must be back soon.
///
/// It is a function and not a closure with something in it: the crate frees what a closure holds after the first request to
/// stop, and there can be more requests after that.
fn on_control(control: ServiceControl) -> ServiceControlHandlerResult {
    let shutdown = ExitReason::SERVICE_STOP | ExitReason::SYSTEM_SHUTDOWN;
    let (reason, name, time) = match control {
        ServiceControl::Interrogate => return ServiceControlHandlerResult::NoError,
        ServiceControl::Stop => (ExitReason::SERVICE_STOP, "SERVICE_CONTROL_STOP", None),
        ServiceControl::Preshutdown => {
            let time = RUNNING.get().map_or(PRESHUTDOWN, |r| r.preshutdown);
            (shutdown, "SERVICE_CONTROL_PRESHUTDOWN", Some(time))
        }
        ServiceControl::Shutdown => (shutdown, "SERVICE_CONTROL_SHUTDOWN", Some(SHUTDOWN)),
        _ => return ServiceControlHandlerResult::NotImplemented,
    };
    report(Progress::asked_to_stop);
    requests::ask(reason, name, time);
    ServiceControlHandlerResult::NoError
}

fn send(running: &Running, report: Report) -> windows_service::Result<()> {
    running.handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: match report.state {
            State::Starting => ServiceState::StartPending,
            State::Running => ServiceState::Running,
            State::Stopping => ServiceState::StopPending,
            State::Stopped => ServiceState::Stopped,
        },
        controls_accepted: match report.state {
            State::Stopped => ServiceControlAccept::empty(),
            // also in a stop: a machine that goes down waits for it then
            _ => {
                ServiceControlAccept::STOP
                    | ServiceControlAccept::PRESHUTDOWN
                    | ServiceControlAccept::SHUTDOWN
            }
        },
        exit_code: ServiceExitCode::Win32(report.code),
        checkpoint: report.checkpoint,
        wait_hint: report.hint.min(DEADLINE),
        process_id: None,
    })
}

/// Tells the service manager what `change` makes of the progress. Does nothing in a console.
pub(super) fn report(change: impl FnOnce(&mut Progress) -> Option<Report>) {
    let Some(running) = RUNNING.get() else {
        return;
    };
    // sent under the lock: the reports of two threads must not change places
    let mut progress = nd_base::lock(&running.progress);
    if let Some(report) = change(&mut progress)
        && let Err(e) = send(running, report)
    {
        tracing::error!(
            "Cannot tell the service manager about {:?}: {e}",
            report.state
        );
    }
}

/// The last report: Windows may end the process at any moment after it. `code` is an error of Windows, whose text is what
/// people read where they start the service, and in the event log.
pub(super) fn stopped(code: u32) {
    report(|progress| progress.stopped(code));
}

fn open(name: &OsStr) -> windows_service::Result<Service> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    manager.open_service(name, ServiceAccess::QUERY_CONFIG)
}

/// How long Windows waits for this service when the machine goes down. It depends on the version of Windows and on who set
/// it. `None` when it cannot be known.
fn preshutdown_timeout(name: &OsStr) -> Option<Duration> {
    let service = open(name).ok()?;
    let mut info = SERVICE_PRESHUTDOWN_INFO::default();
    let mut needed = 0;
    // SAFETY: the service is open, and there is room for what is asked
    let result = unsafe {
        QueryServiceConfig2W(
            service.raw_handle(),
            SERVICE_CONFIG_PRESHUTDOWN_INFO,
            (&raw mut info).cast(),
            size_of::<SERVICE_PRESHUTDOWN_INFO>() as u32,
            &raw mut needed,
        )
    };
    (result != 0).then(|| Duration::from_millis(info.dwPreshutdownTimeout.into()))
}
