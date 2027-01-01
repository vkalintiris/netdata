// SPDX-License-Identifier: GPL-3.0-or-later
//! The texts of `--help` and `--test`.

use std::ffi::{CStr, CString};
use std::fmt::Write as _;
use std::io::{self, Write as _};

use exec_helpers::complain;

use crate::commands::{self, Command, IGT_INTERVAL, Programs, Rule};
use crate::platform;
use crate::program::DIRECTORIES;

pub fn print() {
    // A reader that went away is no error.
    let _ = io::stdout().write_all(text().as_bytes());
}

/// What `--test` shows, on stderr: each argument in single quotes, which no argument can contain.
pub fn print_command_line(program: &CStr, arguments: &[CString]) {
    let mut line = String::new();
    for word in [program]
        .into_iter()
        .chain(arguments.iter().map(|word| word.as_c_str()))
    {
        let _ = write!(line, "'{}' ", word.to_string_lossy());
    }
    complain(format_args!("Command to run: \n{line}"));
}

fn text() -> String {
    let mut commands = String::new();
    for command in commands::all() {
        describe(command, &mut commands);
    }
    let supervised = if cfg!(target_os = "linux") {
        "Linux private supervised command: tegrastats (fixed /usr/bin/tegrastats --interval 1000; requires \
         control/status pipes).\n\n"
    } else {
        ""
    };
    let registry = if cfg!(target_os = "macos") {
        "\nIt may also be a path of up to 511 bytes that starts with IOService:/, and then include @, ( and )."
    } else {
        ""
    };
    let trusted = if platform::ONLY_TRUSTED_PROGRAMS {
        "\nThey, and every directory and link on the way to them, must belong to root, be writable by nobody else, and have \
         no\naccess control list. So programs of Homebrew, which belong to the user that installed it, do not run. Install \
         them\nfrom a package whose files belong to root. A copy of Homebrew's program that is given to root is no way out: \
         it may\nstill load libraries that a user can change."
    } else {
        ""
    };
    let path = DIRECTORIES.join(":");
    format!(
        "
ndsudo

Copyright 2018-2026 Netdata Inc.

A helper to allow Netdata run privileged commands.

  --test
    print the generated command that will be run, without running it.

  --help
    print this message.

The following commands are supported:

{commands}{supervised}Executables without an absolute path are looked up in {path}{trusted}

Variables given as {{{{variable}}}} are expected on the command line as:
  --variable VALUE

VALUE can include letters, digits, spaces, underscores, hyphens, slashes, periods, commas, colons, and equals signs.
VALUE must not start with '-', unless the command lists the variable under \"May start with '-'\".
For smartctl, --deviceName is the usual name of a disk or of a RAID controller in /dev, or another path below /dev
without '.' or '..' that leads to a block device; --deviceType is auto, ata, scsi, sat[,auto][,N], nvme[,0xNSID],
usbcypress, usbprolific, usbsunplus[/sat], usbjmicron[,p][,N], usbasm1352r,N, sntasmedia[/sat], sntrealtek[/sat],
sntjmicron[,0xNSID][/sat], or, also after sat[,auto][,N]+ or scsi+, one of megaraid,N, 3ware,N, cciss,N, areca,N[/E],
hpt,L/M[/N], aacraid,H,L,ID, sssraid,E,S.{registry}
For nvme, --device is /dev/nvmeN or /dev/nvmeNnN. For intel_gpu_top, --interval is a number of milliseconds from
{} to {}.
For varnishstat-stats, --instanceName is an instance name without '/' (not '.' or '..'), or an absolute path to
a directory that neither it nor any of its parents is owned by or writable by the calling user, whose parents
are searchable by the calling user (on macOS, none may have an access control list; on FreeBSD, none may have an NFSv4
access control list beyond the permission bits). Its parents must belong to root or to the owner of the directory and
be writable by nobody else. The resolved path is passed to varnishstat.

",
        IGT_INTERVAL.start(),
        IGT_INTERVAL.end()
    )
}

fn describe(command: &Command, text: &mut String) {
    let programs = match command.programs {
        Programs::InPath(names) => names.join(" "),
        Programs::Trusted(path) => path.to_owned(),
    };
    let _ = write!(
        text,
        "- Command    : {}\n  Executables: {programs}\n  Parameters : {}\n",
        command.name, command.template
    );
    for (variable, rule) in command.rules {
        let _ = match rule {
            Rule::LeadingDashAllowed | Rule::VarnishInstance => {
                writeln!(text, "  May start with '-': {{{{{variable}}}}}")
            }
            _ => Ok(()),
        };
    }
    text.push('\n');
}
