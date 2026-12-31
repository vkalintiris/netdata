// SPDX-License-Identifier: GPL-3.0-or-later
//! The patterns of `chip` statements: `lm78-*`, `*-isa-0290`, `lm75-i2c-1-48`.

use crate::bus::{Bus, BusKind, sdio_device};

/// What a pattern is matched against.
pub(crate) struct ChipName<'a> {
    pub driver: &'a str,
    pub bus: Bus,
    /// The i2c adapters of this system, as number and name.
    pub adapters: &'a [(u32, String)],
}

/// One pattern. `None` matches anything.
#[derive(Debug, PartialEq)]
pub(super) struct Selector {
    pub driver: Option<String>,
    pub bus: BusPattern,
    pub address: Option<u32>,
}

#[derive(Debug, PartialEq)]
pub(super) enum BusPattern {
    Any,
    Kind(BusKind, Option<u32>),
    /// An i2c bus by the name of its adapter, which a `bus` statement gave a number.
    Adapter(String),
    /// A number that no `bus` statement declared.
    Nothing,
}

impl Selector {
    pub fn parse(pattern: &str) -> Option<Selector> {
        let (driver, rest) = match pattern.strip_prefix("*-") {
            Some(rest) => (None, rest),
            None => {
                let (driver, rest) = pattern.split_once('-')?;
                (Some(driver.to_owned()), rest)
            }
        };
        if rest == "*" {
            return Some(Selector {
                driver,
                bus: BusPattern::Any,
                address: None,
            });
        }

        let (kind, mut rest) = rest.split_once('-')?;
        let kind = BusKind::from_name(kind)?;
        if kind == BusKind::Sdio && rest != "*" {
            let (number, address) = sdio_device(rest)?;
            return Some(Selector {
                driver,
                bus: BusPattern::Kind(kind, Some(number)),
                address: Some(address),
            });
        }
        let mut number = None;
        if kind.numbered() {
            let (text, after) = rest.split_once('-')?;
            if text != "*" {
                number = Some(text.parse().ok()?);
            }
            rest = after;
        }
        let address = match rest {
            "*" => None,
            hex => {
                let digits = hex.strip_prefix("0x").or_else(|| hex.strip_prefix("0X"));
                Some(u32::from_str_radix(digits.unwrap_or(hex), 16).ok()?)
            }
        };

        Some(Selector {
            driver,
            bus: BusPattern::Kind(kind, number),
            address,
        })
    }

    pub fn matches(&self, chip: &ChipName<'_>) -> bool {
        let bus = match &self.bus {
            BusPattern::Any => true,
            BusPattern::Kind(kind, number) => {
                *kind == chip.bus.kind && number.is_none_or(|n| n == chip.bus.number)
            }
            BusPattern::Adapter(name) => {
                chip.bus.kind == BusKind::I2c
                    && chip
                        .adapters
                        .iter()
                        .find(|(_, adapter)| adapter == name)
                        .is_some_and(|(number, _)| *number == chip.bus.number)
            }
            BusPattern::Nothing => false,
        };
        bus && self.driver.as_deref().is_none_or(|d| d == chip.driver)
            && self.address.is_none_or(|a| a == chip.bus.address)
    }
}
