// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs a program and kills it right before one of its system calls that change something.
//!
//! usage: trace NUMBER LOG PROGRAM [ARGUMENT]...
//!
//! The log gets one line for each such call. With the number 0 the program is not killed. The exit code is that of the
//! program, or `KILLED`. With `stop:NUMBER` or `parent:NUMBER`, the parent gets SIGTERM or is killed instead.

use std::ffi::CString;
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::FileExt;

pub const KILLED: i32 = 99;

/// What the kernel tells about a system call, without the parts for its end.
#[repr(C)]
#[derive(Default)]
struct Info {
    op: u8,
    _pad: [u8; 3],
    arch: u32,
    instruction_pointer: u64,
    stack_pointer: u64,
    nr: u64,
    args: [u64; 6],
    _rest: [u64; 4],
}

const ENTRY: u8 = 1;

/// The calls, with the argument that is a path.
fn describe(info: &Info) -> Option<(&'static str, Option<u64>)> {
    let nr = info.nr as libc::c_long;
    let args = &info.args;
    let creates = |flags: u64| flags as i32 & (libc::O_CREAT | libc::O_TRUNC) != 0;
    #[cfg(target_arch = "x86_64")]
    match nr {
        libc::SYS_rename | libc::SYS_unlink | libc::SYS_rmdir | libc::SYS_mkdir => {
            let name = match nr {
                libc::SYS_rename => "rename",
                libc::SYS_mkdir => "mkdir",
                _ => "unlink",
            };
            return Some((name, Some(args[0])));
        }
        libc::SYS_open if creates(args[1]) => return Some(("create", Some(args[0]))),
        libc::SYS_symlink => return Some(("symlink", Some(args[1]))),
        libc::SYS_vfork | libc::SYS_fork => return Some(("spawn", None)),
        libc::SYS_chmod => return Some(("chmod", Some(args[0]))),
        _ => {}
    }
    Some(match nr {
        libc::SYS_openat if creates(args[2]) => ("create", Some(args[1])),
        libc::SYS_write | libc::SYS_pwrite64 | libc::SYS_writev if args[0] > 2 => ("write", None),
        libc::SYS_copy_file_range | libc::SYS_sendfile => ("copy", None),
        libc::SYS_fsync | libc::SYS_fdatasync | libc::SYS_syncfs => ("sync", None),
        libc::SYS_renameat | libc::SYS_renameat2 => ("rename", Some(args[1])),
        libc::SYS_unlinkat => ("unlink", Some(args[1])),
        libc::SYS_mkdirat => ("mkdir", Some(args[1])),
        libc::SYS_symlinkat => ("symlink", Some(args[2])),
        libc::SYS_linkat => ("link", Some(args[1])),
        libc::SYS_fchmod | libc::SYS_fchmodat | libc::SYS_fchown | libc::SYS_fchownat => {
            ("chmod", None)
        }
        libc::SYS_ftruncate => ("write", None),
        libc::SYS_utimensat => ("time", None),
        libc::SYS_kill | libc::SYS_pidfd_send_signal => ("signal", None),
        _ => return None,
    })
}

/// The flags are the first argument, or the first field of a structure.
fn starts_a_process(pid: libc::pid_t, info: &Info) -> bool {
    let flags = match info.nr as libc::c_long {
        libc::SYS_clone => info.args[0],
        libc::SYS_clone3 => {
            let mut flags = [0; 8];
            let memory = File::open(format!("/proc/{pid}/mem")).unwrap();
            memory.read_exact_at(&mut flags, info.args[0]).unwrap();
            u64::from_ne_bytes(flags)
        }
        _ => return false,
    };
    flags & libc::CLONE_THREAD as u64 == 0
}

fn text_at(pid: libc::pid_t, address: u64) -> String {
    let mut buffer = [0; 256];
    let memory = File::open(format!("/proc/{pid}/mem")).unwrap();
    let n = memory.read_at(&mut buffer, address).unwrap_or(0);
    let end = buffer[..n].iter().position(|b| *b == 0).unwrap_or(n);
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

pub fn main(args: &[String]) -> i32 {
    // SAFETY: getppid() has no preconditions.
    let parent = unsafe { libc::getppid() };
    let (number, victim) = match args[0].split_once(':') {
        None => (&args[0][..], None),
        Some(("stop", number)) => (number, Some(libc::SIGTERM)),
        Some((_, number)) => (number, Some(libc::SIGKILL)),
    };
    let number: usize = number.parse().unwrap();
    let mut log = File::create(&args[1]).unwrap();
    let program: Vec<CString> = args[2..]
        .iter()
        .map(|a| CString::new(a.as_str()).unwrap())
        .collect();
    let mut argv: Vec<_> = program.iter().map(|a| a.as_ptr()).collect();
    argv.push(std::ptr::null());

    // SAFETY: this process has one thread, and the child only asks to be traced, stops and executes the program.
    let child = unsafe {
        let child = libc::fork();
        if child == 0 {
            libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0);
            libc::raise(libc::SIGSTOP);
            libc::execv(argv[0], argv.as_ptr());
            libc::_exit(127);
        }
        child
    };
    let mut count = 0;
    let mut killed = false;
    let mut is_set_up = false;
    loop {
        let mut status = 0;
        // Every thread of the program is traced, but not what it starts.
        // SAFETY: status is valid for writing.
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::__WALL) };
        if pid < 0 {
            return KILLED;
        }
        if libc::WIFEXITED(status) || libc::WIFSIGNALED(status) {
            if pid == child {
                return if killed {
                    KILLED
                } else {
                    nd_manager::setup::exit_code(status)
                };
            }
            continue;
        }
        let mut pass_on = 0;
        let event = status >> 16;
        match libc::WSTOPSIG(status) {
            libc::SIGSTOP if pid == child && !is_set_up => {
                is_set_up = true;
                let options = libc::PTRACE_O_TRACESYSGOOD
                    | libc::PTRACE_O_TRACECLONE
                    | libc::PTRACE_O_TRACEEXEC
                    | libc::PTRACE_O_EXITKILL;
                // SAFETY: the child is stopped and ours.
                let set = unsafe {
                    libc::ptrace(libc::PTRACE_SETOPTIONS, pid, 0, options as libc::c_long)
                };
                assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
            }
            // A new thread.
            libc::SIGSTOP => {}
            signal if signal == libc::SIGTRAP | 0x80 => {
                let mut info = Info::default();
                // PTRACE_GET_SYSCALL_INFO, which libc does not have for musl.
                // SAFETY: the kernel writes at most the given size.
                let got = unsafe { libc::ptrace(0x420e, pid, size_of::<Info>(), &raw mut info) };
                assert!(got > 0, "{}", std::io::Error::last_os_error());
                let spawns = || starts_a_process(pid, &info).then_some(("spawn", None));
                if info.op == ENTRY
                    && !killed
                    && let Some((name, path)) = describe(&info).or_else(spawns)
                {
                    count += 1;
                    let path = path.map(|at| text_at(pid, at)).unwrap_or_default();
                    writeln!(log, "{name} {path}").unwrap();
                    if count == number
                        && let Some(signal) = victim
                    {
                        // SAFETY: it is the service, which waits for this process.
                        unsafe { libc::kill(parent, signal) };
                    } else if count == number {
                        killed = true;
                        // SAFETY: the child was not waited for yet.
                        unsafe { libc::kill(child, libc::SIGKILL) };
                        continue;
                    }
                }
            }
            libc::SIGTRAP if event != 0 => {}
            signal => pass_on = signal,
        }
        // It may have been killed meanwhile.
        // SAFETY: the thread is stopped and ours.
        unsafe { libc::ptrace(libc::PTRACE_SYSCALL, pid, 0, pass_on as libc::c_long) };
    }
}
