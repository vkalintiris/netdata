// SPDX-License-Identifier: GPL-3.0-or-later
use std::hash::Hash;

use indexmap::{Equivalent, IndexMap};

use crate::Charts;

/// What a module keeps for one device.
pub trait Device {
    /// The device is not there any more: end its charts.
    fn gone(&mut self);
}

impl<S> Device for Charts<S> {
    fn gone(&mut self) {
        self.obsolete();
    }
}

/// A device that is known, but has nothing to show.
impl<D: Device> Device for Option<D> {
    fn gone(&mut self) {
        if let Some(device) = self {
            device.gone();
        }
    }
}

/// Devices that come and go, in the order they came.
pub struct Devices<K, D> {
    all: IndexMap<K, (D, bool)>,
}

impl<K, D> Default for Devices<K, D> {
    fn default() -> Self {
        Self {
            all: IndexMap::new(),
        }
    }
}

/// The devices during a scan.
pub struct Scan<'a, K, D> {
    all: &'a mut IndexMap<K, (D, bool)>,
    next: usize,
}

impl<K: Hash + Eq, D: Device> Devices<K, D> {
    /// Looks at the devices there are. `scan` visits each one; those it did not visit are gone when it returns Ok. After an
    /// error they all stay, because a file that cannot be read says nothing about the devices.
    pub fn scan<T, E>(
        &mut self,
        scan: impl FnOnce(&mut Scan<'_, K, D>) -> Result<T, E>,
    ) -> Result<T, E> {
        self.all.values_mut().for_each(|(_, seen)| *seen = false);
        let result = scan(&mut Scan {
            all: &mut self.all,
            next: 0,
        })?;
        self.all.retain(|_, (device, seen)| {
            if !*seen {
                device.gone();
            }
            *seen
        });
        Ok(result)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&K, &D)> {
        self.all.iter().map(|(key, (device, _))| (key, device))
    }
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut D> {
        self.all.values_mut().map(|(device, _)| device)
    }
    pub fn len(&self) -> usize {
        self.all.len()
    }
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }
}

impl<K: Hash + Eq, D> Scan<'_, K, D> {
    /// Also those that are not visited stay, as when the user keeps the charts of devices that are gone.
    pub fn keep_all(&mut self) {
        self.all.values_mut().for_each(|(_, seen)| *seen = true);
    }
    /// The device with this key; `new` makes it when it is seen for the first time.
    pub fn visit<Q>(&mut self, key: &Q, new: impl FnOnce() -> D) -> &mut D
    where
        Q: ?Sized + Hash + Equivalent<K> + ToOwned<Owned = K>,
    {
        // the kernel lists them in the same order each time
        let expected = self.all.get_index(self.next);
        let at = if expected.is_some_and(|(there, _)| key.equivalent(there)) {
            self.next
        } else {
            match self.all.get_index_of(key) {
                Some(at) => at,
                None => self.all.insert_full(key.to_owned(), (new(), true)).0,
            }
        };
        self.next = at + 1;
        let (device, seen) = &mut self.all[at];
        *seen = true;
        device
    }
}
