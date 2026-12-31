// SPDX-License-Identifier: GPL-3.0-or-later
//! Pairs the virtual ethernet interfaces of a process's network namespace with their other ends on the host.

use std::{fs::File, io, os::unix::fs::MetadataExt};

use nix::sched::{CloneFlags, setns};

use crate::{
    files,
    links::{self, Interface},
    pairs::Pairs,
    paths::Host,
};

/// Adds the pairs of `pid`. It leaves this process in another network namespace.
pub fn find(host: &Host, pid: i32, pairs: &mut Pairs) {
    if let Err(error) = look(host, pid, pairs) {
        tracing::error!(
            source = "collector",
            "cannot see the interfaces of pid {pid}: {error}"
        );
    }
}

fn look(host: &Host, pid: i32, pairs: &mut Pairs) -> io::Result<()> {
    // under a prefix the host is that of its first process, which need not be the one this process is in
    let mounted = !host.prefix.as_os_str().is_empty();
    let outside = files::network_namespace(&host.proc, if mounted { "1" } else { "self" })?;
    let inside = files::network_namespace(&host.proc, &pid.to_string())?;
    if same(&outside, &inside)? {
        tracing::debug!(
            source = "collector",
            "pid {pid} has the network of the host"
        );
        return Ok(());
    }
    if mounted {
        // the kernel refuses anything that is not a network namespace
        setns(outside, CloneFlags::CLONE_NEWNET)?;
    }
    let host_interfaces = links::interfaces()?;
    if !host_interfaces.iter().any(Interface::is_paired) {
        tracing::debug!(source = "collector", "the host has no paired interfaces");
        return Ok(());
    }
    setns(inside, CloneFlags::CLONE_NEWNET)?;
    pair(&host_interfaces, &links::interfaces()?, pairs);
    Ok(())
}

fn same(one: &File, other: &File) -> io::Result<bool> {
    let identity = |file: &File| file.metadata().map(|data| (data.dev(), data.ino()));
    Ok(identity(one)? == identity(other)?)
}

fn pair(host: &[Interface], inside: &[Interface], pairs: &mut Pairs) {
    for outer in host.iter().filter(|interface| interface.is_paired()) {
        for inner in inside.iter().filter(|interface| interface.is_paired()) {
            if outer.index == inner.peer && outer.peer == inner.index {
                pairs.add(&outer.name, &inner.name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface(name: &str, index: u32, peer: u32) -> Interface {
        Interface {
            name: name.into(),
            index,
            peer,
            peer_elsewhere: false,
        }
    }

    fn printed(host: &[Interface], inside: &[Interface]) -> String {
        let mut pairs = Pairs::default();
        pair(host, inside, &mut pairs);
        let mut out = Vec::new();
        pairs.write_to(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_ends_of_a_pair_name_each_other() {
        let host = [
            interface("lo", 1, 1),
            interface("eth0", 2, 2),
            interface("vethA", 5, 2),
            interface("vethB", 7, 2),
        ];
        let inside = [interface("lo", 1, 1), interface("eth0", 2, 7)];
        assert_eq!(printed(&host, &inside), "vethB eth0\n");
    }

    #[test]
    fn ends_with_the_same_number() {
        let elsewhere = |name| Interface {
            peer_elsewhere: true,
            ..interface(name, 4, 4)
        };
        let host = [interface("lo", 1, 1), elsewhere("vethA")];
        let inside = [interface("lo", 1, 1), elsewhere("eth0")];
        assert_eq!(printed(&host, &inside), "vethA eth0\n");
    }

    #[test]
    fn namespaces_are_told_apart_by_their_files() {
        let open = |path| File::open(path).unwrap();
        assert!(
            same(
                &open("/proc/self/ns/net"),
                &open("/proc/thread-self/ns/net")
            )
            .unwrap()
        );
        assert!(!same(&open("/proc/self/ns/net"), &open("/proc/self/ns/uts")).unwrap());
    }
}
