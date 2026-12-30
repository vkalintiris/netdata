// SPDX-License-Identifier: GPL-3.0-or-later
//! What a detection while the daemon runs answered about the fields that can change: the CPUs, the memory, the disk
//! and the default network interface. A field without an answer keeps its value.

use crate::info::{SYSTEM_FIELDS, SystemField, SystemInfo};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuntimeDetection {
    /// A value, or a definite absence.
    answers: Vec<(SystemField, Option<String>)>,
}

impl RuntimeDetection {
    /// `rrdhost_system_info_detected_set()`: the answer for a runtime field, `None` for a definite absence. False,
    /// and nothing recorded, for other fields and for values that cannot be right.
    pub(crate) fn set(&mut self, key: &str, value: Option<&str>) -> bool {
        let Some(field) = SystemField::from_key(key) else {
            return false;
        };
        let description = field.description();
        if !description.runtime {
            return false;
        }
        if let Some(value) = value {
            if value.is_empty() || value == "unknown" {
                return false;
            }
            if description.numeric {
                if !value.bytes().all(|c| c.is_ascii_digit()) {
                    return false;
                }
                let Ok(number) = value.parse::<u64>() else {
                    return false;
                };
                if field == SystemField::HostCores && number > u64::from(u32::MAX) {
                    return false;
                }
                if number == 0 && field != SystemField::HostDiskSpace {
                    return false;
                }
            }
        }
        self.answers.retain(|(known, _)| *known != field);
        self.answers.push((field, value.map(str::to_string)));
        true
    }

    /// The answer of a `--runtime` run: every runtime name exactly once, between the header and the end line.
    pub fn parse(output: &[u8]) -> Option<Self> {
        let mut lines = output
            .strip_prefix(b"NETDATA_SYSTEM_INFO_V1\n")?
            .split_inclusive(|&c| c == b'\n');
        let mut seen = Vec::new();
        let mut network_status = None;
        let mut detection = Self::default();

        loop {
            let line = lines.next()?.strip_suffix(b"\n")?;
            if line == b"NETDATA_SYSTEM_INFO_END" {
                let complete = SYSTEM_FIELDS
                    .iter()
                    .all(|d| !d.runtime || seen.contains(&d.field));
                return (complete && lines.next().is_none()).then_some(detection);
            }
            let mut record = line.split(|&c| c == b'\t');
            let (&[status], key, value, None) = (
                record.next()?,
                record.next()?,
                record.next()?,
                record.next(),
            ) else {
                return None;
            };
            let key = std::str::from_utf8(key).ok()?;
            let field = SystemField::from_key(key)?;
            if !field.description().runtime || seen.contains(&field) || value.contains(&b'\r') {
                return None;
            }
            seen.push(field);
            if key.starts_with("NETDATA_SYSTEM_DEFAULT_INTERFACE_") {
                // the three describe one route, so they succeed or fail together
                if network_status.is_some_and(|known| known != status) {
                    return None;
                }
                network_status = Some(status);
            }
            match status {
                b'V' => {
                    if !detection.set(key, Some(&String::from_utf8_lossy(value))) {
                        return None;
                    }
                }
                b'A' if value.is_empty() => {
                    detection.set(key, None);
                }
                b'F' | b'U' if value.is_empty() => {}
                _ => return None,
            }
        }
    }
}

impl SystemInfo {
    /// `rrdhost_system_info_update()`: takes what a detection answered. True when something changed.
    pub fn update(&mut self, detection: &RuntimeDetection) -> bool {
        let mut changed = false;
        for (field, value) in &detection.answers {
            changed |= self.set(*field, value.as_deref());
        }
        changed
    }
}

#[cfg(test)]
mod tests;
