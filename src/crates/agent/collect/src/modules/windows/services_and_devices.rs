// SPDX-License-Identifier: GPL-3.0-or-later
//! What asks Windows for the services, the batteries and the sensors.

use nd_sys::windows::{
    Report, Sensor, SensorManager, SensorValue, ServiceState, batteries, services,
};

use super::power_supply::{self, Battery, PowerSupply};
use super::sensors::{self, Key, Raw, Sensors};
use super::services::{self as service_states, Services, State};
use super::{Collector, Env, ModuleDef};
use crate::{Failure, Module};

pub(super) const POWER_SUPPLY: ModuleDef = power_supply::entry::<Batteries>();
pub(super) const SENSORS: ModuleDef = sensors::entry::<SensorApi>();
pub(super) const SERVICES: ModuleDef = service_states::entry::<ServiceManager>();

struct Batteries;

impl Collector for Batteries {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let list = || {
            let batteries = batteries()?.into_iter().map(|battery| Battery {
                number: battery.number,
                full_charged_capacity: battery.full_charged_capacity,
                status: battery
                    .status
                    .map(|status| (status.capacity, status.voltage)),
            });
            Ok(batteries.collect())
        };
        Ok(Box::new(PowerSupply::new(env, list)))
    }
}

struct ServiceManager;

impl Collector for ServiceManager {
    const EVERY: u32 = 30;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let list = || {
            let services = services()?.into_iter().map(|service| {
                let state = match service.state {
                    ServiceState::Stopped => State::Stopped,
                    ServiceState::StartPending => State::StartPending,
                    ServiceState::StopPending => State::StopPending,
                    ServiceState::Running => State::Running,
                    ServiceState::ContinuePending => State::ContinuePending,
                    ServiceState::PausePending => State::PausePending,
                    ServiceState::Paused => State::Paused,
                    ServiceState::Unknown => State::Unknown,
                };
                (service.name, state)
            });
            Ok(services.collect())
        };
        Ok(Box::new(Services::new(env, list)))
    }
}

struct SensorApi;

impl Collector for SensorApi {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Sensors::new(env, Api(None))))
    }
}

/// Made at the first collection, on the thread that keeps it.
struct Api(Option<SensorManager>);

impl sensors::Source for Api {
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

impl<'a> sensors::Sensor for Sensor<'a> {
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

impl sensors::Report for Report<'_> {
    fn value(&self, (fmtid, pid): Key) -> Option<Raw> {
        Some(match Report::value(self, fmtid, pid)? {
            SensorValue::Unsigned(value) => Raw::Unsigned(value),
            SensorValue::Float(value) => Raw::Float(value),
            SensorValue::Bool(value) => Raw::Bool(value),
        })
    }
}
