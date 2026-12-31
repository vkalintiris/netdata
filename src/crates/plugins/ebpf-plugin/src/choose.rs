// SPDX-License-Identifier: GPL-3.0-or-later
//! Which legacy file fits the running kernel. Names are `pnetdata_ebpf_mount.5.14.rhf.o`: `p` or `r`, the subject, the kernel for which it was
//! compiled, and `rhf` for kernels of Red Hat.

use crate::kernel::{Kernel, Lineage, Version};

/// What the programs of a file count. Only files with returns know about errors, and they cost more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counts {
    Calls,
    CallsAndErrors,
}

/// Picks the newest file that is not too new, from the names in the directory; for kernels of Red Hat first among those made for them.
pub fn legacy_file<'a>(
    names: impl IntoIterator<Item = &'a str>,
    subject: &str,
    counts: Counts,
    kernel: &Kernel,
) -> Option<&'a str> {
    names
        .into_iter()
        .filter_map(|name| {
            let (version, lineage) = parse(name, subject, counts)?;
            let own = lineage == kernel.lineage;
            let fits = (own || kernel.lineage == Lineage::RedHat)
                && serves(version, lineage, kernel.version);
            fits.then_some(((own, version), name))
        })
        .max()
        .map(|(_, name)| name)
}

fn parse(name: &str, subject: &str, counts: Counts) -> Option<(Version, Lineage)> {
    let letter = match counts {
        Counts::Calls => "p",
        Counts::CallsAndErrors => "r",
    };
    let rest = name
        .strip_prefix(letter)?
        .strip_prefix("netdata_ebpf_")?
        .strip_prefix(subject)?
        .strip_prefix('.')?
        .strip_suffix(".o")?;
    match rest.strip_suffix(".rhf") {
        Some(version) => Some((Version::parse(version)?, Lineage::RedHat)),
        None => Some((Version::parse(rest)?, Lineage::Upstream)),
    }
}

/// A file serves its own kernel and all later ones, with a few exceptions known to those who compile them.
fn serves(file: Version, lineage: Lineage, kernel: Version) -> bool {
    let since = match (lineage, file.major, file.minor) {
        (Lineage::Upstream, 4, 14) | (Lineage::RedHat, 4, 18) => Version::new(4, 11, 0),
        (Lineage::Upstream, 4, 16) => Version::new(4, 15, 0),
        (Lineage::Upstream, 5, 4) => Version::new(4, 17, 0),
        // made for this one release, which differs from those before and after it
        (Lineage::Upstream, 6, 16) => return kernel == file,
        _ => file,
    };
    kernel >= since
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: [&str; 14] = [
        "pnetdata_ebpf_disk.3.10.rhf.o",
        "pnetdata_ebpf_disk.4.14.o",
        "pnetdata_ebpf_disk.4.16.o",
        "pnetdata_ebpf_disk.4.18.rhf.o",
        "pnetdata_ebpf_disk.5.4.o",
        "pnetdata_ebpf_disk.5.4.rhf.o",
        "pnetdata_ebpf_disk.5.11.o",
        "pnetdata_ebpf_disk.5.14.rhf.o",
        "pnetdata_ebpf_disk.6.12.o",
        "pnetdata_ebpf_disk.6.12.rhf.o",
        "pnetdata_ebpf_disk.6.16.2.o",
        "pnetdata_ebpf_disk_buffer.6.12.o",
        "rnetdata_ebpf_disk.5.4.o",
        "README",
    ];

    fn chosen(release: &str) -> Option<&'static str> {
        let kernel = Kernel::parse(release).unwrap();
        let name = legacy_file(FILES, "disk", Counts::Calls, &kernel)?;
        name.strip_prefix("pnetdata_ebpf_disk.")?.strip_suffix(".o")
    }

    #[test]
    fn the_newest_that_is_not_too_new() {
        for (release, file) in [
            ("4.12.0", Some("4.14")),
            ("4.15.0-20-generic", Some("4.16")),
            ("4.19.0-27-amd64", Some("5.4")),
            ("5.10.0-32-amd64", Some("5.4")),
            ("5.15.0-164-generic", Some("5.11")),
            ("6.12.94+deb13-amd64", Some("6.12")),
            ("6.16.2", Some("6.16.2")),
            ("6.17.1", Some("6.12")),
            ("4.9.0", None),
        ] {
            assert_eq!(chosen(release), file, "{release}");
        }
    }

    #[test]
    fn red_hat_has_its_own() {
        for (release, file) in [
            ("3.10.0-1160.el7.x86_64", "3.10.rhf"),
            ("4.18.0-553.el8_10.x86_64", "4.18.rhf"),
            ("5.4.17-2136.338.4.2.el8uek.x86_64", "5.4.rhf"),
            ("5.14.0-687.5.1.el9_8.x86_64", "5.14.rhf"),
            ("6.12.0-124.8.1.el10_1.x86_64", "6.12.rhf"),
        ] {
            assert_eq!(chosen(release), Some(file), "{release}");
        }
    }

    #[test]
    fn red_hat_takes_an_upstream_file_if_it_has_none() {
        let kernel = Kernel::parse("5.14.0-687.5.1.el9_8.x86_64").unwrap();
        let files = [
            "rnetdata_ebpf_x.5.4.o",
            "rnetdata_ebpf_x.5.10.o",
            "rnetdata_ebpf_x.6.12.rhf.o",
        ];
        assert_eq!(
            legacy_file(files, "x", Counts::CallsAndErrors, &kernel),
            Some("rnetdata_ebpf_x.5.10.o")
        );
    }
}
