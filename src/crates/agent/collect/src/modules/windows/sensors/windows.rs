// SPDX-License-Identifier: GPL-3.0-or-later
//! The Sensor API of Windows.

use nd_sys::windows::{Report, Sensor, SensorManager, SensorValue};

use super::{Key, Raw, Sensors, Source};
use crate::modules::windows::{Collector, Env, ModuleDef, windows_module};
use crate::{Failure, Module};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // a driver may keep a call waiting
    thread: "P[sensors]",
    ..windows_module::<SensorApi>("GetSensors")
};

struct SensorApi;

impl Collector for SensorApi {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Sensors::new(env, Api(None))))
    }
}

/// Made at the first collection, on the thread that keeps it.
struct Api(Option<SensorManager>);

impl Source for Api {
    type Sensor<'a> = Sensor<'a>;

    fn sensors(&mut self) -> Result<Vec<Sensor<'_>>, Failure> {
        let manager = match &mut self.0 {
            Some(manager) => manager,
            // a machine without the sensor platform does not get it while it runs
            none => none.insert(SensorManager::new().map_err(Failure::disable)?),
        };
        Ok(manager.sensors()?)
    }
}

impl<'a> super::Sensor for Sensor<'a> {
    type Report = Report<'a>;

    fn id(&self) -> Option<u128> {
        Sensor::id(self).ok()
    }
    fn state(&self) -> u32 {
        Sensor::state(self)
    }
    fn text(&self, (fmtid, pid): Key) -> Option<String> {
        Sensor::text(self, fmtid, pid)
    }
    fn report(&self) -> Option<Report<'a>> {
        Sensor::report(self).ok()
    }
}

impl super::Report for Report<'_> {
    fn value(&self, (fmtid, pid): Key) -> Option<Raw> {
        Some(match Report::value(self, fmtid, pid)? {
            SensorValue::Unsigned(value) => Raw::Unsigned(value),
            SensorValue::Float(value) => Raw::Float(value),
            SensorValue::Bool(value) => Raw::Bool(value),
        })
    }
}
