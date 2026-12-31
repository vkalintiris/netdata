// SPDX-License-Identifier: GPL-3.0-or-later
//! What the files of `/proc` say. Nothing here reads a file, and nothing here copies text.

use memchr::{memchr, memmem, memrchr};

use crate::{
    counters::{Cpu, Effort, Faults, Io},
    system::{Command, Stat, State, Status},
};

/// Set in the flags of a process that the kernel made for itself.
const KERNEL_THREAD: u64 = 0x0020_0000;

/// The numbers of a line, with spaces or tabs between them.
struct Numbers<'a>(&'a [u8]);

impl Numbers<'_> {
    /// One below zero is zero. None at the end, or at what is no number.
    fn next(&mut self) -> Option<u64> {
        let mut rest = self.0;
        while let [b' ' | b'\t', after @ ..] = rest {
            rest = after;
        }
        let negative = matches!(rest, [b'-', ..]);
        if let [b'-', after @ ..] = rest {
            rest = after;
        }
        let mut value: u64 = 0;
        let mut found = false;
        while let [digit @ b'0'..=b'9', after @ ..] = rest {
            value = value.wrapping_mul(10).wrapping_add(u64::from(digit - b'0'));
            found = true;
            rest = after;
        }
        self.0 = rest;
        found.then_some(if negative { 0 } else { value })
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        for _ in 0..count {
            self.next()?;
        }
        Some(())
    }
}

fn number(text: &[u8]) -> u64 {
    Numbers(text).next().unwrap_or(0)
}

/// The lines without their ends.
pub fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = memchr(b'\n', rest).unwrap_or(rest.len());
        let (line, after) = rest.split_at(end);
        rest = after.get(1..).unwrap_or_default();
        Some(line)
    })
}

/// `/proc/PID/stat`. The name is between the first and the last parenthesis, as it may have some itself.
pub fn stat(text: &[u8], guests: bool) -> Option<Stat> {
    let text = text.strip_suffix(b"\n")?;
    let start = memchr(b'(', text)? + 1;
    let end = memrchr(b')', text)?;
    let command = text.get(start..end)?;
    let [b' ', state, rest @ ..] = text.get(end + 1..)? else {
        return None;
    };
    let state = match state {
        b'R' => State::Running,
        b'D' => State::Blocked,
        b'Z' => State::Zombie,
        b'S' => State::Sleeping,
        b'T' => State::Stopped,
        // idle threads of the kernel, which slept until Linux 4.14; dead ones; those that a debugger holds
        _ => State::Other,
    };

    let mut numbers = Numbers(rest);
    let parent = u32::try_from(numbers.next()?).ok()?;
    // process group, session, terminal and its process group
    numbers.skip(4)?;
    let flags = numbers.next()?;
    let minor = numbers.next()?;
    let children_minor = numbers.next()?;
    let major = numbers.next()?;
    let children_major = numbers.next()?;
    let user = numbers.next()?;
    let system = numbers.next()?;
    let children_user = numbers.next()?;
    let children_system = numbers.next()?;
    // priority and nice
    numbers.skip(2)?;
    let threads = numbers.next()?;
    numbers.skip(1)?;
    let started = numbers.next()?;

    let (mut guest, mut children_guest) = (0, 0);
    // old kernels have a shorter line
    if guests && numbers.skip(20).is_some() {
        guest = numbers.next().unwrap_or(0);
        children_guest = numbers.next().unwrap_or(0);
    }

    Some(Stat {
        command: Command::new(command),
        state,
        parent,
        kernel: flags & KERNEL_THREAD != 0,
        threads,
        started,
        own: Effort {
            cpu: without_guest(user, system, guest),
            faults: Faults { minor, major },
        },
        children: Effort {
            cpu: without_guest(children_user, children_system, children_guest),
            faults: Faults {
                minor: children_minor,
                major: children_major,
            },
        },
    })
}

/// The kernel counts the time of guests as time of the user too.
fn without_guest(user: u64, system: u64, guest: u64) -> Cpu {
    Cpu {
        user: user.saturating_sub(guest),
        system,
        guest,
    }
}

/// `/proc/PID/status`. A process that ends has no memory, and older kernels do not tell shared memory or swap.
pub fn status(text: &[u8]) -> Option<Status> {
    let mut status = Status::default();
    let mut owner = false;
    let kilobytes = |text: &[u8]| number(text).saturating_mul(1024);
    for line in lines(text) {
        match line {
            // the second of the four numbers is the effective one
            [b'U', b'i', b'd', b':', ids @ ..] => {
                let mut ids = Numbers(ids);
                ids.skip(1)?;
                status.user = u32::try_from(ids.next()?).ok()?;
                owner = true;
            }
            [b'G', b'i', b'd', b':', ids @ ..] => {
                let mut ids = Numbers(ids);
                ids.skip(1)?;
                status.user_group = u32::try_from(ids.next()?).ok()?;
            }
            [b'V', b'm', rest @ ..] => match rest {
                [b'S', b'i', b'z', b'e', b':', size @ ..] => {
                    status.memory.virtual_size = kilobytes(size);
                }
                [b'R', b'S', b'S', b':', size @ ..] => status.memory.resident = kilobytes(size),
                [b'S', b'w', b'a', b'p', b':', size @ ..] => status.memory.swap = kilobytes(size),
                _ => {}
            },
            [b'R', b's', b's', b'F', b'i', b'l', b'e', b':', size @ ..]
            | [
                b'R',
                b's',
                b's',
                b'S',
                b'h',
                b'm',
                b'e',
                b'm',
                b':',
                size @ ..,
            ] => {
                status.memory.shared = status.memory.shared.saturating_add(kilobytes(size));
            }
            [b'v', ..] => {
                if let Some(count) = line.strip_prefix(b"voluntary_ctxt_switches:") {
                    status.switches.voluntary = number(count);
                }
            }
            [b'n', ..] => {
                if let Some(count) = line.strip_prefix(b"nonvoluntary_ctxt_switches:") {
                    status.switches.involuntary = number(count);
                }
            }
            _ => {}
        }
    }
    owner.then_some(status)
}

/// The line of `/proc/PID/status` with the ids of the process, which Linux has since 4.1.
pub fn namespace_ids(text: &[u8]) -> Vec<u32> {
    let mut ids = lines(text).filter_map(|line| line.strip_prefix(b"NSpid:"));
    let mut ids = Numbers(ids.next().unwrap_or_default());
    std::iter::from_fn(|| u32::try_from(ids.next()?).ok()).collect()
}

/// `/proc/PID/io`.
pub fn io(text: &[u8]) -> Io {
    let mut io = Io::default();
    for line in lines(text) {
        let Some(colon) = memchr(b':', line) else {
            continue;
        };
        let (key, value) = line.split_at(colon);
        let field = match key {
            b"rchar" => &mut io.logical_read,
            b"wchar" => &mut io.logical_written,
            b"syscr" => &mut io.read_calls,
            b"syscw" => &mut io.write_calls,
            b"read_bytes" => &mut io.physical_read,
            b"write_bytes" => &mut io.physical_written,
            _ => continue,
        };
        *field = number(value.get(1..).unwrap_or_default());
    }
    io
}

/// `/proc/PID/limits`: the soft limit of open files. None without one.
pub fn open_files_limit(text: &[u8]) -> Option<u64> {
    lines(text)
        .find_map(|line| line.strip_prefix(b"Max open files"))
        .and_then(|limits| Numbers(limits).next())
}

/// `/proc/PID/smaps_rollup`, in bytes.
pub fn proportional_memory(text: &[u8]) -> Option<u64> {
    lines(text)
        .find_map(|line| line.strip_prefix(b"Pss:"))
        .map(|size| number(size).saturating_mul(1024))
}

/// `/proc/PID/cgroup`. The line of version 2 wins; without one, that of the controller that is most likely to have a
/// group for each container.
pub fn cgroup(text: &[u8]) -> Option<&[u8]> {
    let mut best: Option<(u8, &[u8])> = None;
    for line in lines(text) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let mut parts = line.splitn(3, |byte| *byte == b':');
        let (Some(id), Some(controllers), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if !path.starts_with(b"/") {
            continue;
        }
        if id == b"0" && controllers.is_empty() {
            return Some(path);
        }
        let has = |name: &[u8]| controllers.split(|byte| *byte == b',').any(|c| c == name);
        let rank = if has(b"cpuacct") {
            0
        } else if has(b"blkio") {
            1
        } else if has(b"memory") {
            2
        } else if controllers == b"name=systemd" {
            3
        } else {
            4
        };
        if best.is_none_or(|(least, _)| rank < least) {
            best = Some((rank, path));
        }
    }
    best.map(|(_, path)| path)
}

/// The first line of `/proc/stat`: all processors together.
pub fn cpu(text: &[u8], guests: bool) -> Option<Cpu> {
    let mut numbers = Numbers(text.strip_prefix(b"cpu ")?);
    let user = numbers.next()?;
    let nice = numbers.next()?;
    let system = numbers.next()?;
    let mut guest = 0;
    // idle, waiting for disks, interrupts, and what the host took
    if guests && numbers.skip(5).is_some() {
        guest = numbers.next().unwrap_or(0) + numbers.next().unwrap_or(0);
    }
    Some(without_guest(user.saturating_add(nice), system, guest))
}

/// `/proc/meminfo`, in bytes.
pub fn total_memory(text: &[u8]) -> Option<u64> {
    let at = memmem::find(text, b"MemTotal:")?;
    text.get(at + 9..)
        .map(|size| number(size).saturating_mul(1024))
}

/// How many processors `/proc/stat` has a line for.
pub fn processors(text: &[u8]) -> u64 {
    lines(text)
        .take_while(|line| line.starts_with(b"cpu"))
        .count()
        .saturating_sub(1) as u64
}

#[cfg(test)]
#[path = "parse_tests.rs"]
mod tests;
