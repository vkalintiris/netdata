// SPDX-License-Identifier: GPL-3.0-or-later
//! What the management controller (BMC) tells, and the trait by which the rest of the program asks it. The only
//! implementation is over `libipmimonitoring`; tests use a fake one.
//!
//! The codes are those of `ipmi_monitoring.h`. They stay numbers where the number is part of a chart id.

/// `enum ipmi_monitoring_sensor_units`.
pub mod units {
    pub const CELSIUS: i32 = 0x01;
    pub const FAHRENHEIT: i32 = 0x02;
    pub const VOLTS: i32 = 0x03;
    pub const AMPS: i32 = 0x04;
    pub const RPM: i32 = 0x05;
    pub const WATTS: i32 = 0x06;
    pub const PERCENT: i32 = 0x07;
    pub const UNKNOWN: i32 = 0xFF;
}

/// `enum ipmi_monitoring_sensor_reading_type`: how the value is stored.
pub mod reading_type {
    pub const BOOL: i32 = 0x00;
    pub const UNSIGNED: i32 = 0x01;
    pub const DOUBLE: i32 = 0x02;
    pub const UNKNOWN: i32 = 0xFF;
}

/// `IPMI_MONITORING_SENSOR_TYPE_UNKNOWN`.
pub const TYPE_UNKNOWN: i32 = 0xFFFF;

/// The verdict of the library's state rules on a sensor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Nominal,
    Warning,
    Critical,
    Unknown,
}

impl State {
    /// `enum ipmi_monitoring_state`.
    pub fn from_code(code: i32) -> Self {
        match code {
            0 => Self::Nominal,
            1 => Self::Warning,
            2 => Self::Critical,
            _ => Self::Unknown,
        }
    }

    /// The name of its dimension and in the Function.
    pub fn name(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::Warning => "warning",
            Self::Critical => "critical",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    Bool(u8),
    Unsigned(u32),
    Real(f64),
}

impl Value {
    pub fn as_f64(self) -> f64 {
        match self {
            Self::Bool(v) => v.into(),
            Self::Unsigned(v) => v.into(),
            Self::Real(v) => v,
        }
    }
}

/// One sensor, as one read of all of them found it.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub record_id: i32,
    pub number: i32,
    pub sensor_type: i32,
    pub name: String,
    pub state: State,
    pub units: i32,
    pub reading_type: i32,
    /// None when the sensor has no value now, or never has one.
    pub value: Option<Value>,
}

/// A way to ask a controller. Every call may take seconds, or never return.
pub trait Bmc {
    fn sensors(&mut self) -> Result<Vec<Reading>, String>;
    /// The number of records of the System Event Log.
    fn event_count(&mut self) -> Result<u32, String>;
}
