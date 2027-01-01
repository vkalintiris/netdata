// SPDX-License-Identifier: GPL-3.0-or-later
//! The graphics of this Mac.

use std::{io, time::Duration};

use nd_sys::macos::{
    hid, iokit,
    ioreport::{self, Channel, Subscription, Wanted},
    smc::{Format, Key, Smc},
};

use super::{ENERGY, Gpu, STATES, Source, clocks};
use crate::{
    Env, Every, Failure, Module, Tick,
    modules::macos::sensors::{GRAPHICS_SENSOR, Kind, is_graphics_temperature},
};

const ENERGY_MODEL: Wanted = Wanted {
    group: "Energy Model",
    subgroup: None,
    name: ENERGY[0],
    kind: ioreport::Kind::Number,
};
static WANTED: [Wanted; 3] = [
    Wanted {
        group: "GPU Stats",
        subgroup: Some("GPU Performance States"),
        name: STATES,
        kind: ioreport::Kind::States,
    },
    ENERGY_MODEL,
    Wanted {
        name: ENERGY[1],
        ..ENERGY_MODEL
    },
];

/// Seconds between two tries to open IOReport after an error.
const RETRY_EVERY: u32 = 10;
/// Seconds between two looks for sensors when there are none.
const LOOK_EVERY: u32 = 300;

/// What is open here.
struct Mac {
    subscription: Option<Subscription>,
    retry: Every,
    /// Sensors of IOHID, when some are named after the graphics.
    named: Option<hid::Sensors>,
    look_for_named: Every,
    keys: Option<(Smc, Vec<(Key, Format)>)>,
    look_for_keys: Every,
}

/// The clocks of the graphics. The error says why their use cannot be counted.
fn clocks_of_this_mac() -> io::Result<Vec<f64>> {
    ioreport::check()?;
    let managers = iokit::services(c"AppleARMIODevice")?;
    let manager = managers
        .iter()
        .find(|entry| entry.name().as_deref() == Some("pmgr"));
    let table = manager.and_then(|entry| entry.property("voltage-states9"));
    let clocks = clocks(table.as_ref().and_then(|t| t.bytes()).unwrap_or_default());
    if clocks.is_empty() {
        return Err(io::Error::other(
            "this machine does not tell the clocks of its graphics",
        ));
    }
    Ok(clocks)
}

pub(super) fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let options = env.options();
    let is_enabled = options.boolean("enabled", true);
    let smc_every = options.interval("SMC temperature sample every", 10, 1);
    let end = |why: String| {
        env.shared().graphics.leave_all();
        Err(Failure::Disable(why))
    };
    if !is_enabled {
        return end("it is switched off".into());
    }
    let mut source = Mac {
        subscription: None,
        retry: Every::new(RETRY_EVERY),
        named: None,
        look_for_named: Every::new(LOOK_EVERY),
        keys: None,
        look_for_keys: Every::new(LOOK_EVERY),
    };
    let clocks = match clocks_of_this_mac() {
        Ok(clocks) => clocks,
        Err(error) => {
            let now = Tick::read(env.setup.update_every);
            let has_temperature = !source.named_temperatures(&now).is_empty()
                || source.smc_temperatures(&now).is_some();
            if !has_temperature {
                return end(error.to_string());
            }
            tracing::info!("only the temperature of the graphics is collected: {error}");
            Vec::new()
        }
    };
    Ok(Box::new(Gpu::new(env, source, clocks, smc_every)))
}

impl Mac {
    fn open_keys(&mut self) -> io::Result<()> {
        let smc = Smc::open()?;
        let keys = smc.keys(is_graphics_temperature)?;
        self.keys = Some((smc, keys));
        Ok(())
    }
}

/// The temperatures of the sensors that are named after the graphics. `None` when there is no such sensor.
fn named(sensors: &hid::Sensors) -> Option<Vec<f64>> {
    let all = sensors.all().ok()?;
    let is_of_graphics = |sensor: &&hid::Sensor<'_>| {
        let product = sensor.product();
        product.is_some_and(|product| product.starts_with(GRAPHICS_SENSOR))
    };
    let of_graphics: Vec<_> = all.iter().filter(is_of_graphics).collect();
    let values = of_graphics.iter().filter_map(|sensor| sensor.value());
    let values = values.filter(|value| Kind::Temperature.accepts(*value));
    (!of_graphics.is_empty()).then(|| values.collect())
}

impl Source for Mac {
    fn counted(&mut self, tick: &Tick) -> io::Result<Option<(Duration, Vec<Channel>)>> {
        let subscription = match &mut self.subscription {
            Some(subscription) => subscription,
            None if self.retry.due(tick) => self.subscription.insert(Subscription::open(&WANTED)?),
            None => {
                return Err(io::Error::other(
                    "IOReport gave an error and is asked again",
                ));
            }
        };
        let counted = subscription.since_last();
        if counted.is_err() {
            self.subscription = None;
        }
        counted
    }

    fn named_temperatures(&mut self, tick: &Tick) -> Vec<f64> {
        if self.named.is_none() && self.look_for_named.due(tick) {
            self.named = hid::Sensors::open(hid::Kind::Temperature).ok();
        }
        let values = self.named.as_ref().and_then(named);
        if values.is_none() {
            self.named = None;
        }
        values.unwrap_or_default()
    }

    fn smc_temperatures(&mut self, tick: &Tick) -> Option<Vec<f64>> {
        if self.keys.is_none() && self.look_for_keys.due(tick) {
            // the module of the sensors tells of an SMC that does not answer
            let _ = self.open_keys();
        }
        let (smc, keys) = self.keys.as_ref()?;
        let value = |(key, format): &(Key, Format)| Some((*key, smc.number(*key, *format)?));
        let values: Vec<(Key, f64)> = keys.iter().filter_map(value).collect();
        if values.is_empty() {
            if !keys.is_empty() {
                // look for them anew the next time
                self.look_for_keys = Every::new(LOOK_EVERY);
            }
            self.keys = None;
            return None;
        }
        let values = values.into_iter();
        let sensible = values.filter(|(key, value)| Kind::Temperature.accepts_from(*key, *value));
        Some(sensible.map(|(_, value)| value).collect())
    }
}
