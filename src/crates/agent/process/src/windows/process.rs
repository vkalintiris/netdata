// SPDX-License-Identifier: GPL-3.0-or-later
//! Starting a process, and its end.

use std::ffi::c_void;
use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::os::windows::process::ExitStatusExt as _;
use std::process::ExitStatus;
use std::ptr;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
    RegisterWaitForSingleObject, STARTF_USESTDHANDLES, STARTUPINFOEXW, UnregisterWaitEx,
    UpdateProcThreadAttribute, WT_EXECUTEINWAITTHREAD, WT_EXECUTEONLYONCE,
};

use super::Guardian;
use super::handles::{self, Direction, pipe};
use super::job::Job;
use super::program::{self, Launch};
use crate::child::{Ended, Sent, Started};
use crate::command::{Command, Stderr, Stdout};
use crate::rules;

struct State {
    ended: bool,
    sent: Sent,
}

/// A child and its job. The handle keeps the number of the process from being used again.
pub(crate) struct Process {
    id: u32,
    exit: Exit,
    job: Job,
    state: Mutex<State>,
    keeps_background: bool,
}

pub(crate) fn start(command: &Command, _: &Arc<Guardian>) -> io::Result<Started> {
    let launch = program::launch(command)?;
    let environment = environment(command, &launch)?;

    let (mut our_stdin, mut our_stdout, mut our_stderr) = (None, None, None);
    let stdin = if command.stdin {
        let pipe = pipe(Direction::ToChild)?;
        our_stdin = Some(pipe.ours);
        pipe.theirs
    } else {
        handles::null()?
    };
    let stdout = match command.stdout {
        Stdout::Null => handles::null()?,
        Stdout::Inherit => handles::copy(&io::stdout())?,
        Stdout::Pipe => {
            let pipe = pipe(Direction::FromChild)?;
            our_stdout = Some(pipe.ours);
            pipe.theirs
        }
    };
    let stderr = match &command.stderr {
        Stderr::Null => handles::null()?,
        Stderr::Inherit => handles::copy(&io::stderr())?,
        Stderr::Log(name) => {
            let pipe = pipe(Direction::FromChild)?;
            our_stderr = Some((name.clone(), pipe.ours));
            pipe.theirs
        }
    };

    let job = Job::new()?;
    let (process, id) = create(&launch, &environment, &[stdin, stdout, stderr], &job)?;
    Ok(Started {
        process: Process {
            id,
            // if it fails, the job goes and the child with it
            exit: Exit::of(process)?,
            job,
            state: Mutex::new(State {
                ended: false,
                sent: Sent::Nothing,
            }),
            keeps_background: command.keeps_background,
        },
        stdin: our_stdin,
        stdout: our_stdout,
        stderr: our_stderr,
    })
}

/// On a thread for it: a start takes tens of milliseconds, and as long as a virus scanner wants.
pub(crate) async fn start_aside(
    command: &Command,
    guardian: &Arc<Guardian>,
) -> io::Result<Started> {
    let (command, guardian) = (command.clone(), guardian.clone());
    tokio::task::spawn_blocking(move || start(&command, &guardian))
        .await
        .unwrap_or_else(|e| Err(io::Error::other(e)))
}

fn environment(command: &Command, launch: &Launch) -> io::Result<Vec<u16>> {
    // without it many programs of Windows cannot start, so also a child with an empty environment gets it
    const NEEDED: &str = "SystemRoot";
    let needed = std::env::var_os(NEEDED).map(|value| (NEEDED.into(), value));
    let variables = needed
        .into_iter()
        .chain(command.variables())
        .chain(launch.variable.clone())
        .map(|(name, value)| (name.encode_wide().collect(), value.encode_wide().collect()));
    rules::environment::block(variables).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "a variable for a child has a zero in it",
        )
    })
}

/// What `CreateProcessW` has to know besides its arguments. The values are borrowed until it is dropped.
struct Attributes<'a> {
    /// Opaque; numbers of this size for their alignment.
    list: Vec<usize>,
    values: PhantomData<&'a HANDLE>,
}

impl<'a> Attributes<'a> {
    fn with(attributes: &[(u32, &'a [HANDLE])]) -> io::Result<Self> {
        let count = attributes.len() as u32;
        let mut size = 0;
        // SAFETY: without a list it only tells the size, and returns an error for that
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), count, 0, &raw mut size) };
        let mut list = vec![0usize; size.div_ceil(size_of::<usize>())];
        // SAFETY: the list has the size that was asked for
        let result = unsafe {
            InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), count, 0, &raw mut size)
        };
        if result == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut all = Self {
            list,
            values: PhantomData,
        };
        for (attribute, handles) in attributes {
            // SAFETY: the list is initialized and has room for all; the handles are borrowed for as long as it lives
            let result = unsafe {
                UpdateProcThreadAttribute(
                    all.list.as_mut_ptr().cast(),
                    0,
                    *attribute as usize,
                    handles.as_ptr().cast(),
                    size_of_val(*handles),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            if result == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(all)
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: it was initialized, and is not used after this
        unsafe { DeleteProcThreadAttributeList(self.list.as_mut_ptr().cast()) };
    }
}

/// Starts it inside the job, with these three handles and no others. The new process and its number.
fn create(
    launch: &Launch,
    environment: &[u16],
    stdio: &[OwnedHandle; 3],
    job: &Job,
) -> io::Result<(OwnedHandle, u32)> {
    let handles = stdio.each_ref().map(|handle| handle.as_raw_handle());
    let jobs = [job.as_raw_handle()];
    let mut attributes = Attributes::with(&[
        (PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs),
        (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles),
    ])?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        startup.StartupInfo.hStdInput,
        startup.StartupInfo.hStdOutput,
        startup.StartupInfo.hStdError,
    ] = handles;
    startup.lpAttributeList = attributes.list.as_mut_ptr().cast();

    // Windows may write into it
    let mut line = launch.line.clone();
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: both texts end in zero and the block of variables in two; the startup information is the extended one, as the
    // flag says; all of it lives until the call returns
    let result = unsafe {
        CreateProcessW(
            launch.application.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            environment.as_ptr().cast(),
            ptr::null(),
            &raw const startup.StartupInfo,
            &raw mut made,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call made both handles for us. That of the thread is closed here
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(made.hProcess),
            OwnedHandle::from_raw_handle(made.hThread),
        )
    };
    Ok((process, made.dwProcessId))
}

/// The end of a process, which a thread of Windows waits for, one for many processes.
struct Exit {
    process: OwnedHandle,
    wait: HANDLE,
    /// Told once. Windows has a pointer to it until the wait is taken back.
    told: Arc<Notify>,
}

// SAFETY: the handle of a wait may be used by any thread, and only `drop` uses it
unsafe impl Send for Exit {}
// SAFETY: as above
unsafe impl Sync for Exit {}

impl Exit {
    fn of(process: OwnedHandle) -> io::Result<Self> {
        unsafe extern "system" fn tell(told: *mut c_void, _: bool) {
            // SAFETY: the `Exit` that made the wait keeps it alive until no call of this function is left
            unsafe { &*told.cast::<Notify>() }.notify_one();
        }

        let told = Arc::new(Notify::new());
        let mut wait = ptr::null_mut();
        // SAFETY: the process is open and `told` exists, both until the wait was taken back in `drop`
        let result = unsafe {
            RegisterWaitForSingleObject(
                &raw mut wait,
                process.as_raw_handle(),
                Some(tell),
                Arc::as_ptr(&told).cast(),
                INFINITE,
                WT_EXECUTEINWAITTHREAD | WT_EXECUTEONLYONCE,
            )
        };
        match result {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(Self {
                process,
                wait,
                told,
            }),
        }
    }

    /// Only once. `None` when Windows does not tell the code.
    async fn status(&self) -> Option<ExitStatus> {
        self.told.notified().await;
        let mut code = 0;
        // SAFETY: the process is open, and there is room for the code
        let result = unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &raw mut code) };
        (result != 0).then(|| ExitStatus::from_raw(code))
    }
}

impl Drop for Exit {
    fn drop(&mut self) {
        // SAFETY: the wait is ours. It returns when `tell` is not running and will not run any more
        unsafe { UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE) };
    }
}

impl Process {
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Ends the whole job, whatever is asked for. False when the child has ended.
    pub fn end(&self, how: Sent) -> bool {
        let mut state = nd_base::lock(&self.state);
        if state.ended {
            return false;
        }
        if how > Sent::Nothing {
            if let Err(e) = self.job.end() {
                tracing::error!("cannot end process {} and its children: {e}", self.id);
                return false;
            }
            state.sent = state.sent.max(how);
        }
        true
    }

    pub fn has_ended(&self) -> bool {
        nd_base::lock(&self.state).ended
    }

    /// Waits for the exit. What the child left behind ends too, as it would hold the pipes, unless it may stay.
    pub async fn ended(&self) -> Option<Ended> {
        let status = self.exit.status().await;
        let mut state = nd_base::lock(&self.state);
        let result = if self.keeps_background && state.sent == Sent::Nothing {
            self.job.release()
        } else {
            self.job.end()
        };
        if let Err(e) = result {
            tracing::warn!("cannot settle what process {} left behind: {e}", self.id);
        }
        state.ended = true;
        Some(Ended {
            status,
            sent: state.sent,
        })
    }
}
