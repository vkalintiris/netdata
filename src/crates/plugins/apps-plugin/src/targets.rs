// SPDX-License-Identifier: GPL-3.0-or-later
//! Targets: the sets of processes that get charts of their own.
//!
//! There are three families of them, for applications, users and groups of users. A process is in one target of each.
//! Most targets come and go with processes, so a family has a limit: above it, new names are counted together in the
//! target `other`, until a target that nobody used for long is retired. Those of `apps_groups.conf` stay for ever.

use std::sync::Arc;

use std::hash::Hash;

use app_groups::fit;
use nd_text::sanitize::fix_chart_name;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{charts::TargetCharts, usage::Usage};

/// The place of a target in its family. It is given to another one after the target is retired, which happens only when
/// no process has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TargetId(u32);

#[derive(Default)]
pub struct Target {
    pub name: Arc<str>,
    /// The part of the ids of its charts, which no other target of the family has.
    pub chart_name: Box<str>,
    /// Named in `apps_groups.conf`.
    permanent: bool,
    /// Counts all for which there is no room.
    overflow: bool,
    /// Microseconds.
    last_used: u64,
    pub usage: Usage,
    /// Those that the daemon knows; none before the first process.
    pub charts: Option<TargetCharts>,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most targets of a family that come and go.
    pub targets: usize,
    /// Microseconds without a process until a target is retired.
    pub retire_after: u64,
}

/// The targets of a family, whatever they stand for.
pub struct Targets {
    /// The first word of the ids of charts.
    pub kind: &'static str,
    pub with_charts: bool,
    list: Vec<Option<Target>>,
    chart_names: FxHashSet<Box<str>>,
    overflow: Option<TargetId>,
    limits: Limits,
    limit_logged: bool,
    /// How many come and go now, and how many went.
    pub dynamic: usize,
    pub retired: u64,
}

/// `K` is what a target stands for: a name or a number.
pub struct Family<K> {
    places: FxHashMap<K, TargetId>,
    pub targets: Targets,
}

impl Targets {
    fn new(kind: &'static str, limits: Limits) -> Self {
        Self {
            kind,
            with_charts: true,
            list: Vec::new(),
            chart_names: FxHashSet::default(),
            overflow: None,
            limits,
            limit_logged: false,
            dynamic: 0,
            retired: 0,
        }
    }

    pub fn get(&self, id: TargetId) -> Option<&Target> {
        self.list.get(id.0 as usize)?.as_ref()
    }

    pub fn get_mut(&mut self, id: TargetId) -> Option<&mut Target> {
        self.list.get_mut(id.0 as usize)?.as_mut()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Target> {
        self.list.iter().flatten()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Target> {
        self.list.iter_mut().flatten()
    }

    /// The one with this name; not `other` when a process is called that.
    pub fn named(&self, name: &str) -> Option<TargetId> {
        let places = self.list.iter().enumerate();
        let named = places.filter_map(|(place, target)| Some((place, target.as_ref()?)));
        let place = named
            .filter(|(_, target)| *target.name == *name)
            .min_by_key(|(_, target)| target.overflow)?
            .0;
        Some(TargetId(place as u32))
    }

    fn is_full(&self) -> bool {
        self.dynamic >= self.limits.targets
    }

    /// Whether a process that was counted in `other` could have a target of its own now.
    pub fn has_room_for(&self, id: TargetId) -> bool {
        self.overflow == Some(id) && !self.is_full()
    }

    fn add(&mut self, target: Target) -> TargetId {
        // also those of the configuration and of users
        let name = Box::from(fit(&target.name));
        let chart_name = self.free_chart_name(&name);
        self.chart_names.insert(chart_name.clone());
        let target = Some(Target {
            name: name.into(),
            chart_name,
            ..target
        });
        let free = self
            .list
            .iter_mut()
            .enumerate()
            .find(|(_, place)| place.is_none());
        let place = if let Some((place, free)) = free {
            *free = target;
            place
        } else {
            self.list.push(target);
            self.list.len() - 1
        };
        TargetId(place as u32)
    }

    /// Different names can become the same when they are made fit for an id.
    fn free_chart_name(&self, name: &str) -> Box<str> {
        // a dot is what parts the type of a chart from its name
        let base = String::from_utf8_lossy(&fix_chart_name(name)).replace('.', "_");
        if !self.chart_names.contains(&*base) {
            return base.into();
        }
        (2..)
            .map(|number: u32| format!("{base}_{number}"))
            .find(|name| !self.chart_names.contains(&**name))
            .unwrap_or(base)
            .into()
    }

    fn add_overflow(&mut self, now: u64) -> TargetId {
        let Limits { targets, .. } = self.limits;
        if !self.limit_logged {
            self.limit_logged = true;
            let kind = self.kind;
            tracing::info!(
                "'{kind}' charts reached the limit of {targets} targets; new ones are counted in '{kind}.other' until \
                 idle ones are retired (options 'max-targets' and 'retire-targets-after')"
            );
        }
        let id = self.add(Target {
            name: "other".into(),
            overflow: true,
            last_used: now,
            ..Target::default()
        });
        self.overflow = Some(id);
        id
    }
}

impl<K: Eq + Hash> Family<K> {
    pub fn new(kind: &'static str, limits: Limits) -> Self {
        Self {
            places: FxHashMap::default(),
            targets: Targets::new(kind, limits),
        }
    }

    pub fn add_permanent(&mut self, key: K, name: &str) -> TargetId {
        let id = self.targets.add(Target {
            name: name.into(),
            permanent: true,
            ..Target::default()
        });
        self.places.insert(key, id);
        id
    }

    /// The target of `key`, a new one named by `name`, or `other`.
    pub fn find(&mut self, key: K, now: u64, name: impl FnOnce(&K) -> Arc<str>) -> TargetId {
        if let Some(id) = self.places.get(&key) {
            return *id;
        }
        if self.targets.is_full() {
            let known = self.targets.overflow;
            return known.unwrap_or_else(|| self.targets.add_overflow(now));
        }
        self.targets.dynamic += 1;
        let id = self.targets.add(Target {
            name: name(&key),
            last_used: now,
            ..Target::default()
        });
        self.places.insert(key, id);
        id
    }

    /// Whoever has this key next gets a new target. The old one is retired like any that nobody uses.
    pub fn forget(&mut self, key: &K) {
        self.places.remove(key);
    }

    /// Ends the targets that had no process for long, after `usage` was made anew, and gives them back.
    pub fn retire(&mut self, now: u64) -> Vec<Target> {
        let targets = &mut self.targets;
        let mut retired = Vec::new();
        for (place, slot) in targets.list.iter_mut().enumerate() {
            let Some(target) = slot else { continue };
            if target.usage.processes > 0 {
                target.last_used = now;
            }
            let idle = now.saturating_sub(target.last_used);
            if target.permanent || target.usage.processes > 0 || idle < targets.limits.retire_after
            {
                continue;
            }
            if target.overflow {
                targets.overflow = None;
            } else {
                targets.dynamic -= 1;
                self.places.retain(|_, id| id.0 as usize != place);
            }
            targets.chart_names.remove(&target.chart_name);
            retired.extend(slot.take());
        }
        targets.retired += retired.len() as u64;
        retired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        targets: 2,
        retire_after: 10,
    };

    fn find(family: &mut Family<String>, name: &str, now: u64) -> TargetId {
        let id = family.find(name.into(), now, |name| name.as_str().into());
        family.targets.get_mut(id).unwrap().usage.processes = 1;
        id
    }

    fn chart(family: &Family<String>, id: TargetId) -> &str {
        &family.targets.get(id).unwrap().chart_name
    }

    fn leave(family: &mut Family<String>, id: TargetId) {
        family.targets.get_mut(id).unwrap().usage.processes = 0;
    }

    #[test]
    fn names_that_look_alike_in_ids_get_different_ones() {
        let mut family = Family::new(
            "app",
            Limits {
                targets: 9,
                ..LIMITS
            },
        );
        let one = find(&mut family, "a.b", 0);
        let two = find(&mut family, "a_b", 0);
        let three = find(&mut family, "a b", 0);
        assert_eq!(chart(&family, one), "a_b");
        assert_eq!(chart(&family, two), "a_b_2");
        assert_eq!(chart(&family, three), "a_b_3");
        assert_eq!(find(&mut family, "a.b", 0), one);
    }

    #[test]
    fn above_the_limit_all_new_ones_are_counted_together() {
        let mut family = Family::new("app", LIMITS);
        family.add_permanent("configured".into(), "configured");
        let one = find(&mut family, "one", 0);
        // a real one of the name is not the one that counts the rest
        let real = find(&mut family, "other", 0);
        let three = find(&mut family, "three", 0);
        assert_eq!(find(&mut family, "four", 0), three);
        assert_eq!(
            (chart(&family, real), chart(&family, three)),
            ("other", "other_2")
        );
        assert_eq!(
            find(&mut family, "configured", 0),
            family.places["configured"]
        );
        assert!(!family.targets.has_room_for(three));

        leave(&mut family, one);
        assert!(family.retire(9).is_empty());
        let retired = family.retire(10);
        assert_eq!(retired.len(), 1);
        assert_eq!(&*retired[0].name, "one");
        assert!(family.targets.has_room_for(three));
        assert!(!family.targets.has_room_for(real));
        let own = find(&mut family, "three", 10);
        assert_ne!(own, three);

        // `other` ends like the rest
        leave(&mut family, three);
        family.retire(20);
        assert_eq!((family.targets.dynamic, family.targets.retired), (2, 2));
        assert_eq!(
            {
                let five = find(&mut family, "five", 20);
                chart(&family, five)
            },
            "other_2"
        );
    }

    #[test]
    fn ids_have_a_limit() {
        let mut family = Family::new("app", LIMITS);
        let long = "x".repeat(1200);
        family.add_permanent(long.clone(), &long);
        let other = find(&mut family, &format!("{long}y"), 0);
        assert_eq!(chart(&family, other), format!("{}_2", &long[..100]));
    }

    #[test]
    fn configured_ones_stay() {
        let mut family: Family<String> = Family::new("app", LIMITS);
        family.add_permanent("configured".into(), "configured");
        assert!(family.retire(1000).is_empty());
    }
}
