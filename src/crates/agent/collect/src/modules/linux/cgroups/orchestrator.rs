// SPDX-License-Identifier: GPL-3.0-or-later
//! What runs a cgroup, told from its path.

use super::record::Orchestrator;

/// A path where `/` and `_` are the same: the two ways of systemd and cgroupfs to write it.
fn normalized(c: u8) -> u8 {
    if c == b'/' { b'_' } else { c }
}

/// What follows each place where `needle` is in the normalized `id`.
fn after_normalized<'a>(id: &'a str, needle: &'a str) -> impl Iterator<Item = &'a [u8]> {
    let id = id.as_bytes();
    (0..id.len()).filter_map(move |at| {
        let (head, tail) = id.get(at..)?.split_at_checked(needle.len())?;
        head.iter()
            .zip(needle.bytes())
            .all(|(c, n)| normalized(*c) == n)
            .then_some(tail)
    })
}

fn after<'a>(id: &'a str, needle: &'a str) -> impl Iterator<Item = &'a [u8]> {
    id.match_indices(needle)
        .filter_map(move |(at, _)| id.as_bytes().get(at + needle.len()..))
}

fn starts_with_hex(text: &[u8], count: usize) -> bool {
    text.iter().take_while(|c| c.is_ascii_hexdigit()).count() >= count
}

fn digits(text: &[u8]) -> usize {
    text.iter().take_while(|c| c.is_ascii_digit()).count()
}

fn ecs_task(id: &str) -> bool {
    after(id, "ecs").any(|rest| match rest.split_first() {
        Some((b'-' | b'_' | b'/' | b'.', task)) => starts_with_hex(task, 8),
        _ => false,
    })
}

fn proxmox_lxc(id: &str) -> bool {
    let v1 = || after(id, "lxc_").any(|rest| digits(rest) > 0);
    let v2 = || {
        let number = id.strip_prefix("/lxc/").map(str::as_bytes);
        number.is_some_and(|rest| {
            let count = digits(rest);
            count > 0 && matches!(rest.get(count), None | Some(b'/'))
        })
    };
    v1() || v2()
}

fn proxmox_qemu(id: &str) -> bool {
    after_normalized(id, "qemu.slice_")
        .next()
        .is_some_and(|rest| {
            let count = digits(rest);
            count > 0 && rest.get(count..) == Some(b".scope")
        })
}

fn qemu_scope(id: &str) -> bool {
    let is = |part: &str| part.starts_with("qemu-") && part.ends_with(".scope");
    // any component, so that the children of a machine are of it; a service that is named `qemu-...` is not
    id.rsplit('/').next().is_some_and(is) || id.split('/').skip(1).any(is)
}

fn machine_service(id: &str) -> bool {
    id.strip_prefix("/machine.slice/")
        .is_some_and(|name| !name.contains('/') && name.ends_with(".service"))
}

/// Without the services of systemd, which the pattern of the options decides.
pub(super) fn detect(id: &str, proxmox: bool) -> Orchestrator {
    let has = |text| id.contains(text);
    let hex_after = |needle| after(id, needle).any(|rest| starts_with_hex(rest, 8));
    let normalized_has = |needle| after_normalized(id, needle).next().is_some();
    let normalized_hex = |needle| after_normalized(id, needle).any(|r| starts_with_hex(r, 8));

    if has("kubepods") {
        Orchestrator::Kubernetes
    } else if has("lxc.payload.")
        || has("lxc.monitor.")
        || (normalized_has("machine.slice_machine") && has("-lxc"))
        || (proxmox && proxmox_lxc(id))
    {
        Orchestrator::Lxc
    } else if (normalized_has("machine.slice_machine") && has("-qemu"))
        || has(".libvirt-qemu")
        || (proxmox && proxmox_qemu(id))
        || qemu_scope(id)
    {
        Orchestrator::Kvm
    } else if has("/docker/")
        || hex_after("docker-")
        || normalized_hex("system.slice_containerd.service_cpuset_")
        || normalized_hex("system.slice_containerd.service_cpuset-")
        || normalized_hex("system.slice_containerd.service_docker-")
        || ecs_task(id)
    {
        Orchestrator::Docker
    } else if has("/podman/")
        || hex_after("podman-")
        || hex_after("libpod-")
        || hex_after("libpod-conmon-")
    {
        Orchestrator::Podman
    } else if machine_service(id) {
        Orchestrator::Nspawn
    } else {
        Orchestrator::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::linux::cgroups::config::SERVICES;
    use nd_text::SimplePattern;

    // The answers of `discovery_classify_orchestrator()` of C, compiled from its sources and fed these paths (those of its
    // own test among them): path, whether this is a Proxmox host, and the number.
    #[test]
    fn as_c_tells_them() {
        let cases = include_str!("../../../../tests/fixtures/cgroups/orchestrator.tsv");
        let services = SimplePattern::words(SERVICES);
        for line in cases.lines() {
            let mut fields = line.split('\t');
            let (id, proxmox, number) = (fields.next(), fields.next(), fields.next());
            let (Some(id), Some(proxmox), Some(number)) = (id, proxmox, number) else {
                panic!("{line}");
            };
            let found = match detect(id, proxmox == "1") {
                Orchestrator::Unknown if services.matches(id) => Orchestrator::Systemd,
                found => found,
            };
            assert_eq!((found as u16).to_string(), number, "{id} {proxmox}");
        }
    }
}
