// SPDX-License-Identifier: GPL-3.0-or-later
//! Which process holds which socket. The kernel knows only the other way round, so all processes are looked through.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;

use super::proc_fs::ProcFs;
use crate::{Identity, Process, ProcessDetails, Report};

/// Readers of the list have limits for a line.
const MAX_COMMAND_LINE: u64 = 8191;

/// The processes that hold `wanted`, by inode of the socket.
pub fn owners(
    proc: &ProcFs,
    mut wanted: HashSet<u64>,
    details: ProcessDetails,
    report: &mut Report,
) -> HashMap<u64, Arc<Process>> {
    let mut owners = HashMap::new();
    let mut pids = proc.pids().unwrap_or_else(|error| {
        report.warn(format!("cannot list processes: {error}"));
        Vec::new()
    });
    // the first one to be found counts, and PID 1 should count last
    if pids.first() == Some(&1) {
        pids.rotate_left(1);
    }
    for pid in pids {
        if wanted.is_empty() {
            break;
        }
        report.processes += 1;
        let sockets = match proc.sockets_of(pid) {
            Ok(sockets) => sockets,
            Err(error) => {
                // otherwise it has ended
                if error.kind() == io::ErrorKind::PermissionDenied {
                    report.processes_denied += 1;
                }
                continue;
            }
        };
        let mut process = None;
        for inode in sockets {
            if wanted.remove(&inode) {
                let process = process.get_or_insert_with(|| Arc::new(describe(proc, pid, details)));
                owners.insert(inode, process.clone());
            }
        }
    }
    if report.processes_denied > 0 && !wanted.is_empty() {
        report.warn(format!(
            "without the privileges to look at {} of {} processes, {} sockets have no known owner",
            report.processes_denied,
            report.processes,
            wanted.len()
        ));
    }
    owners
}

fn describe(proc: &ProcFs, pid: u32, details: ProcessDetails) -> Process {
    let identity = || parse_stat(&proc.read(&format!("{pid}/stat")).ok()?);
    let command_line = || {
        proc.read_at_most(&format!("{pid}/cmdline"), MAX_COMMAND_LINE)
            .map(|bytes| in_one_line(&bytes))
            .unwrap_or_default()
    };
    Process {
        pid,
        identity: details.identity.then(identity).flatten(),
        command_line: details.command_line.then(command_line).unwrap_or_default(),
    }
}

/// `1234 (name) S 1 ...`: the name may hold spaces and parentheses.
fn parse_stat(stat: &[u8]) -> Option<Identity> {
    let stat = String::from_utf8_lossy(stat);
    let (start, rest) = stat.rsplit_once(')')?;
    let (_, name) = start.split_once('(')?;
    let mut fields = rest.split_ascii_whitespace();
    Some(Identity {
        name: name.to_owned(),
        // the fields 4 and 22 of `man 5 proc_pid_stat`; the first one here is field 3
        parent: fields.nth(1)?.parse().ok()?,
        start_time: fields.nth(17)?.parse().ok()?,
    })
}

/// Arguments end with a zero byte. The line is a field of a list with `|` between the fields.
fn in_one_line(command_line: &[u8]) -> String {
    let line: Vec<u8> = command_line
        .iter()
        .map(|byte| match byte {
            0 => b' ',
            b'|' => b'_',
            control if control.is_ascii_control() => b'_',
            other => *other,
        })
        .collect();
    String::from_utf8_lossy(line.trim_ascii()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    const ALL: ProcessDetails = ProcessDetails {
        identity: true,
        command_line: true,
    };

    fn add_process(proc: &Path, pid: u32, name: &str, command_line: &[u8], files: &[&str]) {
        let directory = proc.join(pid.to_string());
        std::fs::create_dir_all(directory.join("fd")).unwrap();
        for (number, target) in files.iter().enumerate() {
            symlink(target, directory.join(format!("fd/{number}"))).unwrap();
        }
        std::fs::write(directory.join("cmdline"), command_line).unwrap();
        let stat = format!(
            "{pid} ({name}) S 7 1 1 0 -1 4194560 9 0 0 0 1 2 0 0 20 0 1 0 98765 1000 10 18446744073709551615\n"
        );
        std::fs::write(directory.join("stat"), stat).unwrap();
    }

    #[test]
    fn finds_the_process_of_each_socket() {
        let proc = tempfile::tempdir().unwrap();
        // the way of a service that systemd opened a socket for, with a child
        add_process(
            proc.path(),
            1,
            "systemd",
            b"/sbin/init\0",
            &["socket:[10]", "socket:[11]"],
        );
        add_process(
            proc.path(),
            300,
            "my (odd) name",
            b"/bin/served\0-x\0",
            &["/dev/null", "socket:[10]", "pipe:[12]", "socket:[13]"],
        );
        add_process(proc.path(), 1000, "served", b"child\0", &["socket:[10]"]);
        std::fs::create_dir(proc.path().join("400")).unwrap(); // just ended

        let mut report = Report::default();
        let found = owners(
            &ProcFs::fixture(proc.path()),
            HashSet::from([10, 11, 12, 99]),
            ALL,
            &mut report,
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[&11].pid, 1);
        assert_eq!(
            *found[&10],
            Process {
                pid: 300,
                identity: Some(Identity {
                    name: "my (odd) name".to_owned(),
                    parent: 7,
                    start_time: 98765,
                }),
                command_line: "/bin/served -x".to_owned(),
            }
        );
        assert_eq!((report.processes, report.processes_denied), (4, 0));
    }

    #[test]
    fn stops_when_all_are_found_and_reads_only_what_is_asked() {
        let proc = tempfile::tempdir().unwrap();
        add_process(proc.path(), 5, "a", b"a\0", &["socket:[10]"]);
        add_process(proc.path(), 6, "b", b"b\0", &["socket:[11]"]);
        let mut report = Report::default();
        let details = ProcessDetails {
            identity: false,
            command_line: true,
        };
        let proc = ProcFs::fixture(proc.path());
        let found = owners(&proc, HashSet::from([10]), details, &mut report);
        assert_eq!(report.processes, 1);
        assert_eq!(found[&10].identity, None);
        assert_eq!(found[&10].command_line, "a");
    }

    #[test]
    fn a_command_line_fits_into_a_field() {
        assert_eq!(in_one_line(b"sh\0-c\0a | b\nc\0"), "sh -c a _ b_c");
        assert_eq!(
            in_one_line(b"nginx: master process\0\0\0"),
            "nginx: master process"
        );
        assert_eq!(in_one_line(b""), "");
        assert_eq!(in_one_line(b"\0\0"), "");
        assert_eq!(in_one_line("ü\0".as_bytes()), "ü");
        assert_eq!(in_one_line(b"a\xff"), "a\u{fffd}");
    }
}
