// SPDX-License-Identifier: GPL-3.0-or-later
//! Which kernel is running, as far as the choice of the programs depends on it.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead as _, BufReader, Write as _},
};

use nd_plugin::Environment;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl Version {
    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Reads the numbers at the start of a text like `6.12.94+deb13-amd64` or `5.4`; a missing patch is 0.
    pub fn parse(text: &str) -> Option<Self> {
        let end = text
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(text.len());
        let mut numbers = text.get(..end)?.split('.');
        let major = numbers.next()?.parse().ok()?;
        let minor = numbers.next()?.parse().ok()?;
        let patch = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        Some(Self::new(major, minor, patch))
    }
}

/// Red Hat moves features of newer kernels into its old ones, so programs compiled for the upstream kernel of the same number do not fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lineage {
    Upstream,
    RedHat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kernel {
    pub version: Version,
    pub lineage: Lineage,
}

impl Kernel {
    pub fn running() -> io::Result<Self> {
        let release = fs::read_to_string("/proc/sys/kernel/osrelease")?;
        Self::parse(release.trim()).ok_or_else(|| {
            io::Error::other(format!("cannot understand the kernel release {release:?}"))
        })
    }

    /// The release of the kernel (`uname -r`) decides alone: a container may have another distribution than its host.
    pub fn parse(release: &str) -> Option<Self> {
        let version = Version::parse(release)?;
        let lineage = if is_red_hat(release, version) {
            Lineage::RedHat
        } else {
            Lineage::Upstream
        };
        Some(Self { version, lineage })
    }

    /// Kernels before 4.11 lack what the programs need, except those of Red Hat.
    pub fn is_supported(&self) -> bool {
        self.version >= Version::new(4, 11, 0) || self.lineage == Lineage::RedHat
    }

    /// Whether maps and programs may come with a description of their types (BTF).
    pub fn knows_types(&self) -> bool {
        self.version >= Version::new(5, 0, 0) || self.lineage == Lineage::RedHat
    }

    /// Whether the user or Netdata listed the running kernel as one that eBPF programs make fail. Each line is the beginning of how such
    /// a kernel calls itself.
    pub fn is_rejected(&self, environment: &Environment) -> bool {
        const LIST: &str = "ebpf_kernel_reject_list.txt";
        let user = environment.user_config_dir();
        let lists = [
            user.join("ebpf.d").join(LIST),
            user.join(LIST),
            environment.stock_config_dir().join("ebpf.d").join(LIST),
        ];
        let list = lists.iter().find_map(|path| fs::read_to_string(path).ok());
        // Ubuntu tells more there
        let name = fs::read_to_string("/proc/version_signature")
            .or_else(|_| fs::read_to_string("/proc/version"));
        match (list, name) {
            (Some(list), Ok(name)) => is_in_list(&list, &name),
            _ => false,
        }
    }

    /// Oracle's UEK 6 has BTF, but the CO-RE programs were never shown to work there.
    pub fn can_use_core(&self) -> bool {
        !(self.lineage == Lineage::RedHat && (self.version.major, self.version.minor) == (5, 4))
    }

    /// The function behind a system call; since 4.17 its name carries the architecture.
    pub fn syscall_function(&self, call: &str) -> String {
        if self.version < Version::new(4, 17, 0) {
            format!("sys_{call}")
        } else {
            format!("__x64_sys_{call}")
        }
    }
}

/// Where its file system for tracing can be.
const TRACING: [&str; 2] = ["/sys/kernel/tracing", "/sys/kernel/debug/tracing"];

/// Before Linux 4.17 each probe has an entry in a file, and aya leaves them there. Those that no program uses do nothing, but would become
/// more with each start. The kernel refuses to remove one that is in use.
pub fn remove_unused_probes() {
    let files = TRACING.map(|mount| format!("{mount}/kprobe_events"));
    let Some((file, entries)) = files
        .iter()
        .find_map(|file| Some((file, fs::read_to_string(file).ok()?)))
    else {
        return;
    };
    for name in probes_of_aya(&entries) {
        let entry = OpenOptions::new().append(true).open(file);
        // in one write, which the kernel takes as one command
        let _ = entry.and_then(|mut entry| entry.write_all(format!("-:{name}\n").as_bytes()));
    }
}

/// A line is `p:kprobes/aya_1978_p_vfs_write_0x0_1 vfs_write`.
fn probes_of_aya(entries: &str) -> impl Iterator<Item = &str> {
    entries.lines().filter_map(|line| {
        let (_, name) = line.split_whitespace().next()?.split_once(':')?;
        name.starts_with("kprobes/aya_").then_some(name)
    })
}

/// The kernel's description of the fields of a tracepoint, from wherever its file system is mounted.
pub fn tracepoint_format(category: &str, name: &str) -> Option<String> {
    TRACING.iter().find_map(|mount| {
        fs::read_to_string(format!("{mount}/events/{category}/{name}/format")).ok()
    })
}

/// The first symbol of the kernel's code.
pub const CODE_START: &str = "_stext";

/// Compilers split some functions: a small half goes into the callers, the larger one becomes `function.part.18`. This is how far
/// that is from [`CODE_START`]. Kernels of some years refuse its name, because of the dots, but take a symbol and a distance.
pub fn part_of(function: &str) -> Option<u64> {
    let symbols = File::open("/proc/kallsyms").ok()?;
    let lines = BufReader::new(symbols).lines().map_while(Result::ok);
    part_in_symbols(lines, function)
}

/// A line has an address, a kind, a name, and for modules theirs. All addresses are zero for those who may not see them.
fn part_in_symbols(lines: impl Iterator<Item = String>, function: &str) -> Option<u64> {
    let (mut start, mut part) = (None, None);
    for line in lines {
        let mut words = line.split_whitespace();
        let (Some(address), Some(name)) = (words.next(), words.nth(1)) else {
            continue;
        };
        let is_part = || {
            let number = name.strip_prefix(function)?.strip_prefix(".part.")?;
            Some(number.bytes().all(|byte| byte.is_ascii_digit()))
        };
        if name == CODE_START {
            start = u64::from_str_radix(address, 16).ok();
        } else if is_part() == Some(true) {
            part = u64::from_str_radix(address, 16).ok();
        }
        if let (Some(start), Some(part)) = (start, part) {
            // nothing is far from the start; hidden addresses give 0
            return part.checked_sub(start).filter(|distance| *distance > 0);
        }
    }
    None
}

fn is_in_list(list: &str, name: &str) -> bool {
    let mut lines = list.lines().filter(|line| !line.trim().is_empty());
    lines.any(|line| name.starts_with(line))
}

/// `.el8_10`, `.el7h` (CloudLinux), `.vz7` (Virtuozzo) and `.el8uek` of UEK 6. ELRepo and later UEKs are upstream kernels with such a name.
fn is_red_hat(release: &str, version: Version) -> bool {
    if release.contains(".elrepo") {
        return false;
    }
    let after_digits = [".el", ".vz"].iter().find_map(|tag| {
        let rest = release.split_once(tag)?.1;
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if end == 0 { None } else { rest.get(end..) }
    });
    match after_digits {
        None => false,
        Some(rest) if rest.starts_with("uek") => (version.major, version.minor) == (5, 4),
        Some(rest) => rest.is_empty() || rest.starts_with(['.', '_', 'h']),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_of_many_systems() {
        use Lineage::{RedHat, Upstream};
        for (release, version, lineage) in [
            ("6.12.94+deb13-amd64", (6, 12, 94), Upstream),
            ("5.15.0-164-generic", (5, 15, 0), Upstream),
            ("4.18.0-553.el8_10.x86_64", (4, 18, 0), RedHat),
            ("5.14.0-687.5.1.el9_8.x86_64", (5, 14, 0), RedHat),
            ("6.12.0-124.8.1.el10_1.x86_64", (6, 12, 0), RedHat),
            ("3.10.0-1160.119.1.vz7.224.4", (3, 10, 0), RedHat),
            ("4.18.0-553.lve.el7h.x86_64", (4, 18, 0), RedHat),
            ("5.4.17-2136.338.4.2.el8uek.x86_64", (5, 4, 17), RedHat),
            ("5.15.0-303.171.5.2.el8uek.x86_64", (5, 15, 0), Upstream),
            ("6.17.8-1.el9.elrepo.x86_64", (6, 17, 8), Upstream),
            ("7.0-rc3", (7, 0, 0), Upstream),
        ] {
            let version = Version::new(version.0, version.1, version.2);
            assert_eq!(
                Kernel::parse(release),
                Some(Kernel { version, lineage }),
                "{release}"
            );
        }
        assert_eq!(Kernel::parse("unknown"), None);
    }

    #[test]
    fn entries_of_probes() {
        let entries = "p:kprobes/aya_1978_p_vfs_write_0x0_1 vfs_write\nr8:kprobes/aya_1_r_x_0x0_2 x\np:kprobes/mine vfs_read\n";
        let ours: Vec<_> = probes_of_aya(entries).collect();
        assert_eq!(
            ours,
            [
                "kprobes/aya_1978_p_vfs_write_0x0_1",
                "kprobes/aya_1_r_x_0x0_2"
            ]
        );
    }

    #[test]
    fn split_functions() {
        let part = |text: &str| part_in_symbols(text.lines().map(str::to_owned), "release_task");
        let whole = "ffffffff9b200000 T _stext\nffffffff9b27c150 T release_task\n";
        assert_eq!(part(whole), None);
        let split = format!("{whole}ffffffff9b27ae40 t release_task.part.18");
        assert_eq!(part(&split), Some(0x7ae40));
        assert_eq!(part(&format!("{split}.cold")), None);
        assert_eq!(part("0 T _stext\n0 t release_task.part.18"), None);
    }

    #[test]
    fn kernels_in_the_list() {
        let list = "Ubuntu 4.18.0\n\n";
        assert!(is_in_list(list, "Ubuntu 4.18.0-25.26-generic 4.18.20"));
        assert!(!is_in_list(list, "Ubuntu 5.4.0-1"));
    }

    #[test]
    fn names_of_system_calls() {
        assert_eq!(
            Kernel::parse("4.15.0-20-generic")
                .unwrap()
                .syscall_function("mount"),
            "sys_mount"
        );
        assert_eq!(
            Kernel::parse("4.18.0-553.el8_10.x86_64")
                .unwrap()
                .syscall_function("mount"),
            "__x64_sys_mount"
        );
    }
}
