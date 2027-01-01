// SPDX-License-Identifier: GPL-3.0-or-later
//! The batteries of Windows.

use nd_sys::windows::batteries;

use super::{Battery, PowerSupply};
use crate::modules::windows::{Collector, Env, ModuleDef, windows_module};
use crate::{Failure, Module};

pub(super) const MODULE: ModuleDef = windows_module::<Batteries>("GetPowerSupply");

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
