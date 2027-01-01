// SPDX-License-Identifier: GPL-3.0-or-later
//! The processes of this Mac. Everybody may list them and ask for their paths; of processes of other users only root learns
//! more.
//!
//! A process can end between two questions about it, which is an error like any other: whoever asks leaves it out.

use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::{io, ptr};

use super::{ffi, mach, proc, sysctl};
use crate::procargs::{self, ProcArgs};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// It is being made.
    Starting,
    /// It runs or sleeps: see [`Usage::running`].
    Alive,
    Stopped,
    /// It ended, and its parent did not take note yet.
    Zombie,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    pub parent: i32,
    /// The effective ones.
    pub uid: u32,
    pub gid: u32,
    pub state: State,
    /// At most 16 bytes. [`Process::long_name`] tells more.
    pub name: Vec<u8>,
    /// Microseconds since the epoch, by the clock as it was then. With the number it tells a process from all others.
    pub started: u64,
}

impl Process {
    /// The name that [`Usage::name`] has, also of a process of another user. The kernel tells that only to root, but everybody
    /// gets the path, whose end it is.
    pub fn long_name(&self) -> Vec<u8> {
        if let Ok(about) = proc::info(self.pid, libc::PROC_PIDTBSDINFO, 0) {
            return name_in(&about);
        }
        let path = path(self.pid).unwrap_or_default();
        let name = path.file_name().map(OsStrExt::as_bytes);
        // a process can have another name than its program
        let name = name.filter(|name| name.starts_with(&self.name));
        let name = name.and_then(|name| name.get(..name.len().min(NAME_MAX)));
        name.unwrap_or(&self.name).to_vec()
    }
}

/// What a process did and has. Times are in nanoseconds, memory and disk usage in bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// At most [`NAME_MAX`] bytes.
    pub name: Vec<u8>,
    pub user: u64,
    pub system: u64,
    /// Of children that ended and that it took note of, with all that these had of theirs.
    pub children_user: u64,
    pub children_system: u64,
    pub children_pageins: u64,
    /// These two stay at 2³¹ - 1 when they get there.
    pub faults: u64,
    pub switches: u64,
    /// Faults for which a disk was read.
    pub pageins: u64,
    pub threads: u64,
    /// How many of these run now.
    pub running: u64,
    pub virtual_size: u64,
    pub resident: u64,
    /// To and from disks.
    pub read: u64,
    pub written: u64,
}

/// Longer names of programs are cut.
pub const NAME_MAX: usize = 31;

/// All processes, in no particular order.
pub fn all() -> io::Result<Vec<Process>> {
    let value = sysctl::bytes_of(&[libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL, 0])?;
    let all: Vec<_> = sysctl::structures_in(&value).map(process).collect();
    // no header says how long the structure is, and another release could have another one
    let is_whole = value.len().is_multiple_of(size_of::<ffi::KinfoProc>());
    if is_whole && all.iter().any(|process| process.pid == proc::this()) {
        return Ok(all);
    }
    Err(io::Error::other("this kernel has another kinfo_proc"))
}

fn process(record: ffi::KinfoProc) -> Process {
    Process {
        pid: record.pid,
        parent: record.parent,
        uid: record.uid,
        gid: record.gid,
        state: match u32::from(record.state) {
            libc::SIDL => State::Starting,
            libc::SSTOP => State::Stopped,
            libc::SZOMB => State::Zombie,
            _ => State::Alive,
        },
        name: sysctl::text_in(&record.name),
        started: number(record.started.tv_sec) * 1_000_000 + number(record.started.tv_usec),
    }
}

/// Negative is nothing.
fn number(value: impl TryInto<u64>) -> u64 {
    value.try_into().unwrap_or(0)
}

/// Not for a zombie.
pub fn usage(pid: i32) -> io::Result<Usage> {
    let task: libc::proc_taskallinfo = proc::info(pid, libc::PROC_PIDTASKALLINFO, 0)?;
    let usage = proc::usage(pid)?;
    let (about, task) = (task.pbsd, task.ptinfo);
    Ok(Usage {
        name: name_in(&about),
        user: mach::nanoseconds(task.pti_total_user),
        system: mach::nanoseconds(task.pti_total_system),
        children_user: mach::nanoseconds(usage.ri_child_user_time),
        children_system: mach::nanoseconds(usage.ri_child_system_time),
        children_pageins: usage.ri_child_pageins,
        faults: number(task.pti_faults),
        switches: number(task.pti_csw),
        pageins: usage.ri_pageins,
        threads: number(task.pti_threadnum),
        running: number(task.pti_numrunning),
        virtual_size: task.pti_virtual_size,
        resident: task.pti_resident_size,
        read: usage.ri_diskio_bytesread,
        written: usage.ri_diskio_byteswritten,
    })
}

fn name_in(about: &libc::proc_bsdinfo) -> Vec<u8> {
    let name = Some(sysctl::text_in(&about.pbi_name)).filter(|name| !name.is_empty());
    name.unwrap_or_else(|| sysctl::text_in(&about.pbi_comm))
}

/// The path of its program. Only some processes of the system have none.
pub fn path(pid: i32) -> io::Result<PathBuf> {
    let mut path = vec![0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length = proc::path(pid, &mut path)?;
    path.truncate(length);
    Ok(std::ffi::OsString::from_vec(path).into())
}

/// Shows `read` the arguments of a process, and the path it was started with.
///
/// It can write over both, so they are what it wants to be known as.
pub fn with_arguments<T>(pid: i32, read: impl FnOnce(ProcArgs<'_>) -> T) -> io::Result<T> {
    static MOST: OnceLock<usize> = OnceLock::new();
    let most = || sysctl::number(c"kern.argmax").and_then(|most| most.try_into().ok());
    // only the pages that are filled take memory
    let mut room = vec![0; *MOST.get_or_init(|| most().unwrap_or(1 << 20)) + 1];
    let found = procargs::parse(answer(pid, &mut room)?).ok_or(io::ErrorKind::InvalidData)?;
    Ok(read(found))
}

/// What the kernel says of the arguments, which must leave some of `room` free. If they do not fit, it gives their number as
/// always, but then the **end** of that memory, which is the environment. So to ask for the size first would be wrong: the
/// process can start another program in between, with more arguments.
fn answer(pid: i32, room: &mut [u8]) -> io::Result<&[u8]> {
    let mut numbers = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = room.len();
    let place = room.as_mut_ptr().cast();
    // SAFETY: there are three numbers, and room for `size` bytes. Nothing is set.
    let result = unsafe {
        libc::sysctl(
            numbers.as_mut_ptr(),
            3,
            place,
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        // it ended, or is not ours to see
        let is_gone = error.raw_os_error() == Some(libc::EINVAL);
        return Err(if is_gone {
            io::ErrorKind::NotFound.into()
        } else {
            error
        });
    }
    let filled = room.get(..size).filter(|filled| filled.len() < room.len());
    filled.ok_or(io::ErrorKind::InvalidData.into())
}

/// The arguments, each with a zero at its end. What the program was started with besides, its environment, is not in them.
pub fn arguments(pid: i32) -> io::Result<Vec<u8>> {
    with_arguments(pid, |found| found.arguments.to_vec())
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    /// Kills its process in the end.
    struct Running(Child);

    impl Running {
        /// Waits for its input, which does not come.
        fn cat(arguments: &[&str], name: &str) -> Self {
            let mut command = Command::new("/bin/cat");
            command.arg0(name).args(arguments).env("ND_SECRET", "s");
            Self(command.stdin(Stdio::piped()).spawn().unwrap())
        }

        fn pid(&self) -> i32 {
            self.0.id().cast_signed()
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn find(pid: i32) -> Option<Process> {
        all().unwrap().into_iter().find(|one| one.pid == pid)
    }

    #[test]
    fn this_process_is_among_them() {
        let found = find(proc::this()).unwrap();
        assert_eq!(found.parent, nix::unistd::getppid().as_raw());
        assert_eq!(found.uid, nix::unistd::geteuid().as_raw());
        assert_eq!(found.gid, nix::unistd::getegid().as_raw());
        assert_eq!(found.state, State::Alive);
        // the long name begins with the short one
        let about: libc::proc_bsdinfo = proc::info(found.pid, libc::PROC_PIDTBSDINFO, 0).unwrap();
        let usage = usage(found.pid).unwrap();
        assert!(!found.name.is_empty() && usage.name.starts_with(&found.name));
        let started = about.pbi_start_tvsec * 1_000_000 + about.pbi_start_tvusec;
        assert_eq!(found.started, started);
        // the first process, which is root's
        let first = find(1).unwrap();
        assert_eq!(
            (first.parent, first.uid, &*first.name),
            (0, 0, &b"launchd"[..])
        );
        assert_eq!(first.long_name(), b"launchd");
        assert_eq!(found.long_name(), usage.name);
        // also of others, without root
        let all = all().unwrap();
        let mut long = all
            .iter()
            .filter(|one| one.uid == 0 && one.name.len() == 16);
        assert!(long.any(|one| one.long_name().len() > 16));
        assert_eq!(path(1).unwrap(), PathBuf::from("/sbin/launchd"));
    }

    #[test]
    fn usage_is_what_this_process_knows_of_itself() {
        crate::macos::alone(
            "macos::processes::tests::usage_is_what_this_process_knows_of_itself",
            || {
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(50) {
                    std::hint::black_box(0);
                }
                let (user, _) = crate::processor_time().unwrap();
                let usage = usage(proc::this()).unwrap();
                // microseconds there
                assert!((user..user + 10_000).contains(&(usage.user / 1000)));
                assert!(usage.running > 0 && usage.threads >= usage.running);
                assert!(usage.resident > 1 << 20 && usage.virtual_size > usage.resident);
                assert!(usage.faults > 0 && usage.switches > 0);
            },
        );
    }

    #[test]
    fn what_children_did_comes_with_their_end() {
        // the shell is the parent, so that no other test has a part in it
        let script =
            "/bin/sh -c 'i=0; while [ $i -lt 30000 ]; do i=$((i+1)); done'; echo; read line";
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", script]);
        let shell = shell.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn();
        let mut shell = Running(shell.unwrap());
        let mut line = [0];
        let out = shell.0.stdout.as_mut().unwrap();
        std::io::Read::read_exact(out, &mut line).unwrap();
        let usage = usage(shell.pid()).unwrap();
        let children = usage.children_user + usage.children_system;
        assert!(
            (1_000_000..60_000_000_000).contains(&children),
            "{children}"
        );
        assert!(usage.user + usage.system < children * 10);
    }

    #[test]
    fn arguments_have_no_environment() {
        let given: [(&str, &[&str]); 4] = [
            ("cat", &["-u", "-"]),
            ("cat", &["", "-", ""]),
            ("", &["-"]),
            ("another: title", &["-"]),
        ];
        for (name, more) in given {
            let child = Running::cat(more, name);
            let mut expected = format!("{name}\0");
            more.iter().for_each(|one| expected += &format!("{one}\0"));
            // it is this program until it is `cat`
            let start = Instant::now();
            while !path(child.pid()).is_ok_and(|path| path.ends_with("cat")) {
                assert!(start.elapsed() < Duration::from_secs(20));
            }
            let found = arguments(child.pid()).unwrap();
            assert_eq!(String::from_utf8(found).unwrap(), expected);
            let path = with_arguments(child.pid(), |found| found.path.to_vec());
            assert_eq!(path.unwrap(), b"/bin/cat");
        }
    }

    /// Does something only as the child of the next one.
    #[test]
    fn waits_for_its_input() {
        if std::env::var_os("ND_SYS_TEST_WAITS").is_some() {
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }

    /// Of programs of the system the kernel does not even tell it, but of all others it does.
    #[test]
    fn the_environment_that_the_kernel_tells_does_not_get_out() {
        let own = std::env::current_exe().unwrap();
        for more in [&[][..], &["--nocapture"], &["--skip", ""]] {
            let mut command = Command::new(&own);
            command.args(["--exact", "macos::processes::tests::waits_for_its_input"]);
            command.args(more).env("ND_SYS_TEST_WAITS", "secret");
            let child = command.stdin(Stdio::piped()).stdout(Stdio::null()).spawn();
            let child = Running(child.unwrap());
            let has = |text: &[u8]| text.windows(6).any(|part| part == b"secret");
            let mut room = vec![0; 1 << 20];
            let start = Instant::now();
            while !answer(child.pid(), &mut room).is_ok_and(has) {
                assert!(start.elapsed() < Duration::from_secs(20));
            }
            // with too little room the environment would be in the place of the arguments
            let whole = answer(child.pid(), &mut room).unwrap().to_vec();
            for size in 0..whole.len() + 64 {
                match answer(child.pid(), &mut vec![0; size]) {
                    // it runs, and writes behind its arguments
                    Ok(answer) => {
                        assert_eq!(answer.len(), whole.len());
                        assert_eq!(procargs::parse(answer), procargs::parse(&whole));
                    }
                    Err(_) => assert!(size <= whole.len(), "{size}"),
                }
            }
            let found = arguments(child.pid()).unwrap();
            assert_eq!(
                found.iter().filter(|byte| **byte == 0).count(),
                3 + more.len()
            );
            assert!(found.starts_with(own.as_os_str().as_encoded_bytes()) && !has(&found));
        }
    }

    #[test]
    fn a_zombie_is_listed_and_has_no_usage() {
        let mut child = Running::cat(&[], "cat");
        drop(child.0.stdin.take());
        let start = Instant::now();
        while find(child.pid()).unwrap().state != State::Zombie {
            assert!(start.elapsed() < Duration::from_secs(20));
        }
        assert!(usage(child.pid()).is_err());
        let gone = arguments(child.pid()).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            super::super::parent_and_is_zombie(child.pid()),
            Some((std::process::id(), true))
        );
    }
}
