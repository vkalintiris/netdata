// SPDX-License-Identifier: GPL-3.0-or-later
//! Where the volumes are mounted, by what Windows said at the last scan.
//!
//! The performance counters alone do not do: they call a volume that is mounted in a directory `HarddiskVolume3`, which
//! tells a user nothing, and they leave out the shared volumes of a cluster.

use std::time::Duration;

use nd_text::SimplePattern;

/// What one scan found.
#[derive(Clone, Default)]
pub(super) struct Scan {
    pub volumes: Vec<Volume>,
    /// Those of a cluster, which every node has in one directory.
    pub shared: Vec<Shared>,
    /// False when there may be more.
    pub is_complete: bool,
}

#[derive(Clone)]
pub(super) struct Volume {
    /// `\\?\Volume{...}\`
    pub id: String,
    /// `HarddiskVolume3`; None when Windows did not say it.
    pub device: Option<String>,
    /// All of them, as `C:\`; None when Windows did not say them.
    pub paths: Option<Vec<String>>,
}

#[derive(Clone)]
pub(super) struct Shared {
    /// None for most: Windows does not know them as volumes.
    pub id: Option<String>,
    pub path: String,
}

/// A mounted volume.
struct Mounted {
    id: Option<String>,
    device: Option<String>,
    /// None when the user excluded all its paths.
    path: Option<String>,
    /// The last scan that had it.
    seen: Duration,
}

/// What a scan left out without a reason is kept so long, and so is what gives no values.
pub(super) const GRACE: Duration = Duration::from_secs(180);

#[derive(Default)]
pub(super) struct Registry {
    mounted: Vec<Mounted>,
    is_filled: bool,
}

/// `C:\` and `C:` are one place.
pub(super) fn canonical(path: &str) -> &str {
    path.trim_end_matches('\\')
}

fn is_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

/// The name that a volume with several paths is charted under: a drive letter if it has one, as in the performance
/// counters.
fn best<'a>(paths: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    paths.min_by_key(|path| (!is_drive(path), path.to_ascii_lowercase()))
}

impl Registry {
    pub fn update(&mut self, scan: Scan, now: Duration, excluded: &SimplePattern) {
        let mut found = Vec::new();
        let mut failed = Vec::new();
        for Volume { id, device, paths } in scan.volumes {
            let Some(paths) = paths else {
                failed.push(id);
                continue;
            };
            // one that is mounted nowhere has no other name than that of its device
            if paths.is_empty() {
                continue;
            }
            let paths = paths.iter().map(|path| canonical(path));
            let path = best(paths.filter(|path| !excluded.matches(path)));
            found.push(Mounted {
                path: path.map(str::to_owned),
                id: Some(id),
                device,
                seen: now,
            });
        }
        for Shared { id, path } in scan.shared {
            let is_charted = |m: &Mounted| m.path.is_some() && id.is_some() && m.id == id;
            let path = canonical(&path);
            if !excluded.matches(path) && !found.iter().any(is_charted) {
                found.push(Mounted {
                    path: Some(path.to_owned()),
                    id,
                    device: None,
                    seen: now,
                });
            }
        }
        // what may have been overlooked
        for old in std::mem::take(&mut self.mounted) {
            let is_uncertain =
                !scan.is_complete || old.id.as_ref().is_some_and(|id| failed.contains(id));
            let is_replaced = found
                .iter()
                .any(|new| (new.id.is_some() && new.id == old.id) || new.path == old.path);
            if is_uncertain && !is_replaced && now.saturating_sub(old.seen) < GRACE {
                found.push(old);
            }
        }
        self.mounted = found;
        self.is_filled = true;
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.mounted.iter().filter_map(|m| m.path.as_deref())
    }

    /// The name for an instance of the performance counters. None when it has no chart: the user excluded it, or it is a
    /// device that may be a volume with a better name.
    pub fn name_of<'a>(&'a self, instance: &'a str, excluded: &SimplePattern) -> Option<&'a str> {
        if instance.contains([':', '\\']) {
            let path = canonical(instance);
            return (!excluded.matches(path)).then_some(path);
        }
        if !self.is_filled || excluded.matches(instance) {
            return None;
        }
        let is_it = |m: &&Mounted| m.device.as_deref() == Some(instance);
        if let Some(mounted) = self.mounted.iter().find(is_it) {
            return mounted.path.as_deref();
        }
        // those of a cluster never have a device
        let is_unclear = |m: &Mounted| m.device.is_none() && m.id.is_some();
        (!self.mounted.iter().any(is_unclear)).then_some(instance)
    }
}

#[cfg(test)]
mod tests {
    use nd_text::{PrefixMode, pattern::Separators};

    use super::*;

    fn pattern(text: &str) -> SimplePattern {
        SimplePattern::new(text, Separators::Whitespace, PrefixMode::Exact, false)
    }
    fn volume(number: u32, paths: &[&str]) -> Volume {
        Volume {
            id: format!("id{number}"),
            device: Some(format!("HarddiskVolume{number}")),
            paths: Some(paths.iter().map(ToString::to_string).collect()),
        }
    }
    fn scan(volumes: &[Volume]) -> Scan {
        Scan {
            volumes: volumes.into(),
            shared: Vec::new(),
            is_complete: true,
        }
    }
    fn paths(registry: &Registry) -> Vec<&str> {
        registry.paths().collect()
    }
    const fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn a_volume_has_one_name() {
        let (none, mut registry) = (pattern(""), Registry::default());
        assert_eq!(registry.name_of("C:", &none), Some("C:"));
        assert_eq!(registry.name_of("HarddiskVolume2", &none), None);

        let volumes = [
            volume(1, &[]),
            volume(2, &[r"C:\b\", r"C:\A\"]),
            volume(3, &[r"C:\mnt\", r"E:\"]),
        ];
        registry.update(scan(&volumes), at(0), &none);
        assert_eq!(paths(&registry), [r"C:\A", "E:"]);
        assert_eq!(registry.name_of("HarddiskVolume2", &none), Some(r"C:\A"));
        // mounted nowhere
        let alone = registry.name_of("HarddiskVolume1", &none);
        assert_eq!(alone, Some("HarddiskVolume1"));
    }

    #[test]
    fn excluded_paths_have_no_chart_under_any_name() {
        let (excluded, mut registry) = (pattern(r"c:\\tmp* D:"), Registry::default());
        let volumes = [volume(1, &[r"C:\tmp1\"]), volume(2, &[r"D:\", r"C:\data\"])];
        registry.update(scan(&volumes), at(0), &excluded);
        assert_eq!(paths(&registry), [r"C:\data"]);
        assert_eq!(registry.name_of("HarddiskVolume1", &excluded), None);
        assert_eq!(registry.name_of("D:", &excluded), None);
        assert_eq!(registry.name_of("E:", &excluded), Some("E:"));
    }

    #[test]
    fn a_device_without_a_known_volume_is_left_out_while_one_is_unclear() {
        let (none, mut registry) = (pattern(""), Registry::default());
        let unclear = Volume {
            device: None,
            ..volume(2, &[r"C:\mnt\"])
        };
        registry.update(scan(&[volume(1, &[r"C:\"]), unclear]), at(0), &none);
        assert_eq!(paths(&registry), ["C:", r"C:\mnt"]);
        assert_eq!(registry.name_of("HarddiskVolume2", &none), None);
        assert_eq!(registry.name_of("HarddiskVolume1", &none), Some("C:"));
    }

    #[test]
    fn shared_volumes_of_a_cluster_are_charted_once() {
        let (none, mut registry) = (pattern(""), Registry::default());
        let shared = |id: Option<&str>, path: &str| Shared {
            id: id.map(Into::into),
            path: path.into(),
        };
        registry.update(
            Scan {
                shared: vec![
                    shared(Some("id1"), r"C:\ClusterStorage\Volume1"),
                    shared(None, r"C:\ClusterStorage\Volume2"),
                ],
                ..scan(&[volume(1, &[r"E:\"])])
            },
            at(0),
            &none,
        );
        assert_eq!(paths(&registry), ["E:", r"C:\ClusterStorage\Volume2"]);
        assert!(registry.name_of("HarddiskVolume9", &none).is_some());
    }

    #[test]
    fn what_a_scan_overlooked_stays_for_a_while() {
        let (none, mut registry) = (pattern(""), Registry::default());
        registry.update(
            scan(&[
                volume(1, &[r"C:\"]),
                volume(2, &[r"D:\"]),
                volume(3, &[r"E:\"]),
            ]),
            at(0),
            &none,
        );
        // Windows does not say where the second one is; the third one is gone
        let failed = Volume {
            paths: None,
            ..volume(2, &[])
        };
        let partly = scan(&[volume(1, &[r"C:\"]), failed]);
        registry.update(partly.clone(), at(60), &none);
        assert_eq!(paths(&registry), ["C:", "D:"]);
        registry.update(partly, at(180), &none);
        assert_eq!(paths(&registry), ["C:"]);

        let cut = Scan {
            is_complete: false,
            ..Scan::default()
        };
        registry.update(cut.clone(), at(240), &none);
        assert_eq!(paths(&registry), ["C:"]);
        // another volume has the letter now
        registry.update(
            Scan {
                is_complete: false,
                ..scan(&[volume(4, &[r"C:\"])])
            },
            at(241),
            &none,
        );
        assert_eq!(
            registry.name_of("HarddiskVolume1", &none),
            Some("HarddiskVolume1")
        );
        assert_eq!(registry.name_of("HarddiskVolume4", &none), Some("C:"));
        registry.update(cut, at(500), &none);
        assert!(paths(&registry).is_empty());
    }
}
