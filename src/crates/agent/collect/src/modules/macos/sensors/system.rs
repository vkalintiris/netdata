// SPDX-License-Identifier: GPL-3.0-or-later
//! The sensors of this Mac.

use std::io;

use nd_sys::macos::{
    hid,
    smc::{Format, Key, Smc},
};

use super::{Kind, Sensors, Service, Source, Wishes};
use crate::{Env, Failure, Module};

#[derive(Default)]
struct Mac {
    smc: Option<(Smc, Vec<(Key, Format)>)>,
    /// One client for each kind that was asked for.
    iohid: Vec<(hid::Kind, hid::Sensors)>,
}

pub(super) fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let is_enabled = env.options().boolean("enabled", true);
    let wishes = Wishes::read(env);
    if !is_enabled || !(wishes.smc || wishes.iohid) {
        return Err(Failure::disable("it is switched off"));
    }
    let mut mac = Mac::default();
    let mut has_iohid = || Ok::<_, io::Error>(!mac.iohid(hid::Kind::Temperature)?.is_empty());
    if !(wishes.smc && Smc::exists()) && !(wishes.iohid && has_iohid()?) {
        return Err(Failure::Skip("this machine has no sensors".into()));
    }
    Ok(Box::new(Sensors::new(env, mac, wishes)))
}

impl Source for Mac {
    fn smc(&mut self, look_for_keys: bool) -> io::Result<Vec<(Key, Option<f64>)>> {
        let (smc, keys) = match self.smc.take() {
            Some(known) if !look_for_keys => known,
            _ => {
                let smc = Smc::open()?;
                let keys = smc.keys(|key| Kind::of_key(key).is_some())?;
                (smc, keys)
            }
        };
        let read = |(key, format): &(Key, Format)| (*key, smc.number(*key, *format));
        let values: Vec<_> = keys.iter().map(read).collect();
        // one that gives nothing at all is opened again the next time
        if values.iter().any(|(_, value)| value.is_some()) {
            self.smc = Some((smc, keys));
        }
        Ok(values)
    }

    fn iohid(&mut self, kind: hid::Kind) -> io::Result<Vec<Service>> {
        let at = match self.iohid.iter().position(|(of, _)| *of == kind) {
            Some(at) => at,
            None => {
                self.iohid.push((kind, hid::Sensors::open(kind)?));
                self.iohid.len() - 1
            }
        };
        let Some((_, client)) = self.iohid.get(at) else {
            return Ok(Vec::new());
        };
        let service = |sensor: &hid::Sensor<'_>| Service {
            product: sensor.product(),
            location: sensor.location(),
            registry_id: sensor.registry_id(),
            value: sensor.value(),
        };
        let services = client.all().map(|all| all.iter().map(service).collect());
        if services.is_err() {
            self.iohid.remove(at);
        }
        services
    }
}
