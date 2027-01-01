// SPDX-License-Identifier: GPL-3.0-or-later
//! All processes of the machine, by one call that opens none of them. Microsoft describes only a part of its structure and
//! keeps the right to change it; the task manager and others like it have read it for decades.

use std::io;
use std::os::windows::io::{AsRawHandle, HandleOrNull, OwnedHandle};

use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    NTSTATUS, RtlNtStatusToDosError, STATUS_BUFFER_OVERFLOW, STATUS_BUFFER_TOO_SMALL,
    STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use super::accounts::user_of;
use crate::sid::Sid;

/// A process. All but the sizes, threads and handles are totals since its start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    /// Used again soon after the process ends: only with `started` it says which one it is.
    pub id: u32,
    /// Who started it. That one can be gone, and its id belong to another that started later.
    pub parent: u32,
    /// In steps of 100 ns since 1601.
    pub started: u64,
    /// The file name of its program, without the directory. Empty for the idle process.
    pub name: String,
    pub threads: u32,
    pub handles: u32,
    /// Processor time in user mode, in steps of 100 ns.
    pub user: u64,
    /// The same for the kernel.
    pub system: u64,
    /// It starts again from zero after 32 bits.
    pub page_faults: u32,
    /// Those for which the disk was read. It starts again from zero after 32 bits.
    pub hard_faults: u32,
    /// Bytes of addresses.
    pub virtual_size: u64,
    /// Bytes in memory.
    pub working_set: u64,
    /// Of these the bytes that only this process has.
    pub private_working_set: u64,
    /// Bytes that Windows has promised to it, in memory or in page files.
    pub committed: u64,
    pub read_operations: u64,
    pub write_operations: u64,
    /// By any read: of files, the network, pipes, and of the cache.
    pub read_bytes: u64,
    pub written_bytes: u64,
}

/// `SYSTEM_PROCESS_INFORMATION` with the fields that Microsoft calls reserved.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(non_snake_case)]
struct Record {
    NextEntryOffset: u32,
    NumberOfThreads: u32,
    WorkingSetPrivateSize: u64,
    HardFaultCount: u32,
    NumberOfThreadsHighWatermark: u32,
    CycleTime: u64,
    CreateTime: u64,
    UserTime: u64,
    KernelTime: u64,
    ImageName: UNICODE_STRING,
    BasePriority: i32,
    UniqueProcessId: usize,
    InheritedFromUniqueProcessId: usize,
    HandleCount: u32,
    SessionId: u32,
    UniqueProcessKey: usize,
    PeakVirtualSize: usize,
    VirtualSize: usize,
    PageFaultCount: u32,
    PeakWorkingSetSize: usize,
    WorkingSetSize: usize,
    QuotaPeakPagedPoolUsage: usize,
    QuotaPagedPoolUsage: usize,
    QuotaPeakNonPagedPoolUsage: usize,
    QuotaNonPagedPoolUsage: usize,
    PagefileUsage: usize,
    PeakPagefileUsage: usize,
    PrivatePageCount: usize,
    ReadOperationCount: u64,
    WriteOperationCount: u64,
    OtherOperationCount: u64,
    ReadTransferCount: u64,
    WriteTransferCount: u64,
    OtherTransferCount: u64,
}

/// `SYSTEM_THREAD_INFORMATION`, of which one for each thread lies behind the record of its process.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(non_snake_case)]
struct ThreadRecord {
    KernelTime: u64,
    UserTime: u64,
    CreateTime: u64,
    WaitTime: u32,
    StartAddress: usize,
    UniqueProcess: usize,
    UniqueThread: usize,
    Priority: i32,
    BasePriority: i32,
    ContextSwitches: u32,
    ThreadState: u32,
    WaitReason: u32,
}

/// A buffer for a call that fills it with a structure and the texts to which that points.
#[derive(Debug)]
struct Answer {
    /// Aligned for every structure. Behind the last answer is what was there before.
    words: Vec<u64>,
}

impl Answer {
    fn with_room(size: usize) -> Self {
        Self {
            words: vec![0; size.div_ceil(size_of::<u64>())],
        }
    }

    /// Calls `ask` with an address, a size and a place for the needed size, until there is room.
    fn fill(
        &mut self,
        mut ask: impl FnMut(*mut core::ffi::c_void, u32, *mut u32) -> NTSTATUS,
    ) -> io::Result<()> {
        const LARGEST: usize = 256 << 20;
        loop {
            let size = size_of_val(self.words.as_slice());
            let mut needed = 0;
            let status = ask(
                self.words.as_mut_ptr().cast(),
                u32::try_from(size).unwrap_or(u32::MAX),
                &raw mut needed,
            );
            match status {
                0.. => return Ok(()),
                STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW
                    if size < LARGEST =>
                {
                    // processes can start between two calls
                    let wanted = match needed as usize {
                        needed if needed > size => needed + needed / 8,
                        _ => size * 2,
                    };
                    *self = Self::with_room(wanted);
                }
                _ => {
                    // SAFETY: always safe to call
                    let error = unsafe { RtlNtStatusToDosError(status) };
                    return Err(io::Error::from_raw_os_error(error.cast_signed()));
                }
            }
        }
    }

    /// A structure at an offset in bytes. It is one for which any bytes are valid.
    ///
    /// # Safety
    ///
    /// `T` has only numbers and raw pointers.
    unsafe fn read<T: Copy>(&self, offset: usize) -> Option<T> {
        let end = offset.checked_add(size_of::<T>())?;
        if end > size_of_val(self.words.as_slice()) {
            return None;
        }
        // SAFETY: all of it is in the buffer, and the caller vouches that any bytes will do
        Some(unsafe {
            self.words
                .as_ptr()
                .cast::<u8>()
                .add(offset)
                .cast::<T>()
                .read_unaligned()
        })
    }

    /// A text that lies in the buffer.
    fn text(&self, text: &UNICODE_STRING) -> String {
        let Some(offset) = text.Buffer.addr().checked_sub(self.words.as_ptr().addr()) else {
            return String::new();
        };
        let units = (0..usize::from(text.Length) / 2)
            // SAFETY: a number
            .map_while(|at| unsafe { self.read::<u16>(offset.checked_add(at * 2)?) });
        char::decode_utf16(units)
            .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect()
    }
}

/// The list of all processes. Who asks again and again keeps it: with many processes, finding out how much room the answer
/// takes costs as much as the answer.
#[derive(Debug)]
pub struct ProcessList(Answer);

impl Default for ProcessList {
    fn default() -> Self {
        Self(Answer::with_room(512 << 10))
    }
}

impl ProcessList {
    /// Shows each process to `visit` with what Windows told and its place there, until that returns `true`.
    fn find(&mut self, mut visit: impl FnMut(&Answer, usize, &Record) -> bool) -> io::Result<()> {
        let Self(answer) = self;
        answer.fill(|buffer, size, needed| {
            // SAFETY: the buffer has the size that is given
            unsafe { NtQuerySystemInformation(SystemProcessInformation, buffer, size, needed) }
        })?;
        let mut offset = 0;
        // SAFETY: the structure has only numbers and pointers
        while let Some(record) = unsafe { answer.read::<Record>(offset) } {
            if visit(answer, offset, &record) || record.NextEntryOffset == 0 {
                break;
            }
            offset += record.NextEntryOffset as usize;
        }
        Ok(())
    }

    /// All processes now, the idle process (0) and the kernel (4) too.
    pub fn read(&mut self) -> io::Result<Vec<Process>> {
        let mut processes = Vec::new();
        self.find(|answer, _, record| {
            processes.push(Process {
                // these are numbers in the size of a pointer
                id: record.UniqueProcessId as u32,
                parent: record.InheritedFromUniqueProcessId as u32,
                started: record.CreateTime,
                name: answer.text(&record.ImageName),
                threads: record.NumberOfThreads,
                handles: record.HandleCount,
                user: record.UserTime,
                system: record.KernelTime,
                page_faults: record.PageFaultCount,
                hard_faults: record.HardFaultCount,
                virtual_size: record.VirtualSize as u64,
                working_set: record.WorkingSetSize as u64,
                private_working_set: record.WorkingSetPrivateSize,
                committed: record.PagefileUsage as u64,
                read_operations: record.ReadOperationCount,
                write_operations: record.WriteOperationCount,
                read_bytes: record.ReadTransferCount,
                written_bytes: record.WriteTransferCount,
            });
            false
        })?;
        Ok(processes)
    }
}

/// [`ProcessList::read`] for those who ask once.
pub fn processes() -> io::Result<Vec<Process>> {
    ProcessList::default().read()
}

/// The ids of the threads of this process. Windows lists those of all processes, so it is some work, but the list that it
/// has for threads alone takes several times as long.
pub(super) fn thread_ids() -> io::Result<Vec<u32>> {
    let own = std::process::id() as usize;
    let mut ids = Vec::new();
    ProcessList::default().find(|answer, offset, record| {
        if record.UniqueProcessId != own {
            return false;
        }
        let first = offset + size_of::<Record>();
        ids.extend((0..record.NumberOfThreads as usize).map_while(|at| {
            // SAFETY: the structure has only numbers
            unsafe { answer.read::<ThreadRecord>(first + at * size_of::<ThreadRecord>()) }
                .map(|thread| thread.UniqueThread as u32)
        }));
        true
    })?;
    Ok(ids)
}

/// A process with the right to ask about it.
pub(super) fn open(process: u32) -> io::Result<OwnedHandle> {
    // SAFETY: the call makes a new handle, which nobody else has
    let handle = unsafe {
        HandleOrNull::from_raw_handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process))
    };
    OwnedHandle::try_from(handle).map_err(|_| io::Error::last_os_error())
}

/// The command line of a process, as the one who started it wrote it. Processes of other users need
/// [`super::enable_debug_privilege`].
pub fn command_line(process: u32) -> io::Result<String> {
    let process = open(process)?;
    let mut answer = Answer::with_room(1024);
    answer.fill(|buffer, size, needed| {
        // SAFETY: the process is open, and the buffer has the size that is given
        unsafe {
            NtQueryInformationProcess(
                process.as_raw_handle(),
                ProcessCommandLineInformation,
                buffer,
                size,
                needed,
            )
        }
    })?;
    // SAFETY: the structure has only numbers and a pointer
    let text = unsafe { answer.read::<UNICODE_STRING>(0) };
    Ok(text.map_or_else(String::new, |text| answer.text(&text)))
}

/// Who runs a process. Those of other users need [`super::enable_debug_privilege`].
pub fn process_user(process: u32) -> io::Result<Sid> {
    let process = open(process)?;
    // SAFETY: the process is open
    unsafe { user_of(process.as_raw_handle()) }
}

// what is not for this size of pointers would need another structure
const _: () = assert!(size_of::<Record>() == 256 && size_of::<ThreadRecord>() == 80);

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn a_child_is_found() {
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/c", "set /p x= & rem marked"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let all = processes().unwrap();
        let find = |id| all.iter().find(|process| process.id == id).unwrap().clone();
        let (own, other) = (find(std::process::id()), find(child.id()));
        assert_eq!(other.parent, own.id);
        assert_eq!(other.name.to_lowercase(), "cmd.exe");
        assert!(other.started >= own.started && own.started > 0);
        assert!(own.threads > 0 && own.handles > 0 && own.page_faults > 0);
        assert!(own.private_working_set > 0 && own.private_working_set <= own.working_set);
        assert!(own.virtual_size > own.working_set && own.committed > 0);
        assert!(own.read_bytes > 0 && own.read_operations > 0);
        assert!(
            all.iter()
                .any(|process| process.id == 4 && process.name == "System")
        );

        let (id, (stop, wait)) = (|| super::super::thread_id() as u32, mpsc::channel::<()>());
        let thread = std::thread::spawn(move || (id(), wait.recv()).0);
        let ids = thread_ids().unwrap();
        drop(stop);
        assert!(ids.contains(&id()) && ids.contains(&thread.join().unwrap()));

        assert!(command_line(other.id).unwrap().ends_with("rem marked\""));
        let user = process_user(other.id).unwrap();
        assert_eq!(user, process_user(own.id).unwrap());
        assert!(crate::windows::account_of(&user).is_ok());
        drop(child.stdin.take());
        child.wait().unwrap();
    }

    #[test]
    fn a_list_grows_once_and_is_read_again() {
        let mut list = ProcessList(Answer::with_room(8));
        let has_own = |all: &[Process]| all.iter().any(|p| p.id == std::process::id());
        assert!(has_own(&list.read().unwrap()));
        let room = list.0.words.len();
        assert!(room > 1000);
        for _ in 0..3 {
            assert!(has_own(&list.read().unwrap()));
        }
        // not twice as large, for the same list
        assert!(list.0.words.len() < room * 2);
    }

    #[test]
    fn a_process_that_does_not_exist() {
        // ids are multiples of four
        assert!(command_line(u32::MAX - 1).is_err());
        assert!(process_user(u32::MAX - 1).is_err());
    }
}
