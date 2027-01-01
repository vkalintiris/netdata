// SPDX-License-Identifier: GPL-3.0-or-later
//! The sensors that macOS has among its input devices (IOHID): temperatures, currents and voltages, with the names of Apple.
//! The functions are in IOKit, but have no documentation.
//!
//! Each [`Sensor::value`] can wait for the hardware: all of one kind take 50 ms.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::{io, ptr};

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};

use super::cf::Value;
use super::private::{Given, Lent, Library, owned, owned_as};

struct Api {
    create: unsafe extern "C" fn(*const c_void) -> Given,
    set_matching: unsafe extern "C" fn(&CFType, &CFDictionary),
    copy_services: unsafe extern "C" fn(&CFType) -> Given,
    copy_property: unsafe extern "C" fn(&CFType, &CFString) -> Given,
    registry_id: unsafe extern "C" fn(&CFType) -> Lent,
    copy_event: unsafe extern "C" fn(&CFType, i64, i32, i64) -> Given,
    float_value: unsafe extern "C" fn(&CFType, i32) -> f64,
}

impl Api {
    fn load() -> io::Result<Self> {
        let library = Library::open(c"/System/Library/Frameworks/IOKit.framework/IOKit")?;
        // SAFETY: these are their types, as other programs found them. They did not change since macOS 11
        unsafe {
            Ok(Self {
                create: library.function(c"IOHIDEventSystemClientCreate")?,
                set_matching: library.function(c"IOHIDEventSystemClientSetMatching")?,
                copy_services: library.function(c"IOHIDEventSystemClientCopyServices")?,
                copy_property: library.function(c"IOHIDServiceClientCopyProperty")?,
                registry_id: library.function(c"IOHIDServiceClientGetRegistryID")?,
                copy_event: library.function(c"IOHIDServiceClientCopyEvent")?,
                float_value: library.function(c"IOHIDEventGetFloatValue")?,
            })
        }
    }

    fn get() -> io::Result<&'static Self> {
        static API: OnceLock<Result<Api, String>> = OnceLock::new();
        let api = API.get_or_init(|| Self::load().map_err(|error| error.to_string()));
        api.as_ref()
            .map_err(|error| io::Error::other(error.as_str()))
    }
}

/// What a sensor measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// In degrees Celsius.
    Temperature,
    /// In amperes; see [`Sensor::value`].
    Current,
    /// In volts; see [`Sensor::value`].
    Voltage,
}

impl Kind {
    /// The usage page and the usage of its devices.
    fn usage(self) -> [i32; 2] {
        match self {
            Self::Temperature => [0xff00, 5],
            Self::Current => [0xff08, 2],
            Self::Voltage => [0xff08, 3],
        }
    }

    /// The type of its events.
    fn event(self) -> i32 {
        match self {
            Self::Temperature => 15,
            Self::Current | Self::Voltage => 25,
        }
    }
}

/// A client of the system of input devices that sees the sensors of one kind.
pub struct Sensors {
    api: &'static Api,
    client: CFRetained<CFType>,
    kind: Kind,
}

impl Sensors {
    pub fn open(kind: Kind) -> io::Result<Self> {
        let api = Api::get()?;
        // SAFETY: no allocator is the usual one, and the client is ours
        let client = unsafe { owned((api.create)(ptr::null())) };
        let client = client.ok_or_else(|| io::Error::other("IOHID accepts no client"))?;
        let names = ["PrimaryUsagePage", "PrimaryUsage"].map(CFString::from_static_str);
        let usage = kind.usage().map(CFNumber::new_i32);
        let wanted = CFDictionary::from_slices(
            &names.each_ref().map(|name| &**name),
            &usage.each_ref().map(|number| &**number),
        );
        // SAFETY: both are objects of the types that it wants
        unsafe { (api.set_matching)(&client, wanted.as_opaque()) };
        Ok(Self { api, client, kind })
    }

    /// Those there are now.
    pub fn all(&self) -> io::Result<Vec<Sensor<'_>>> {
        // SAFETY: the client is one, and the list is ours
        let list = unsafe { owned_as::<CFArray>((self.api.copy_services)(&self.client)) };
        let list = list.ok_or_else(|| io::Error::other("IOHID gives no sensors"))?;
        // SAFETY: what is in the list are objects
        let list = unsafe { list.cast_unchecked::<CFType>() };
        let sensor = |service| Sensor { of: self, service };
        Ok(list.iter().map(sensor).collect())
    }
}

/// One sensor.
pub struct Sensor<'a> {
    /// Its object uses the client without a reference of its own: without the client, a question for a value crashes.
    of: &'a Sensors,
    service: CFRetained<CFType>,
}

impl Sensor<'_> {
    fn property(&self, name: &'static str) -> Option<Value> {
        let name = CFString::from_static_str(name);
        // SAFETY: the service and the name are what it wants, and the property is ours
        let property = unsafe { owned((self.of.api.copy_property)(&self.service, &name)) };
        Value::of(&*property?)
    }

    /// Its name, which several can have.
    pub fn product(&self) -> Option<String> {
        Some(self.property("Product")?.text()?.to_owned())
    }

    /// Where it is, usually as a number, which stays the same after a boot. Its bytes are the key that the sensor has in
    /// the SMC.
    pub fn location(&self) -> Option<Value> {
        self.property("LocationID")
    }

    /// Its number in the registry, until the next boot.
    pub fn registry_id(&self) -> Option<u64> {
        // SAFETY: the service is one. What it lends lives as long as the service, and is copied here
        let id = unsafe { (self.of.api.registry_id)(&self.service).as_ref() };
        Value::of(id?)?.unsigned()
    }

    /// What it measures now. Some sensors give none.
    pub fn value(&self) -> Option<f64> {
        let event = self.of.kind.event();
        // SAFETY: the service is one, and the event is ours
        let found = unsafe { owned((self.of.api.copy_event)(&self.service, event.into(), 0, 0)) };
        // SAFETY: the event has this type, whose first field has this number
        let value = unsafe { (self.of.api.float_value)(&*found?, event << 16) };
        let value = match self.of.kind {
            Kind::Temperature => value,
            Kind::Current | Kind::Voltage => electrical(value),
        };
        value.is_finite().then_some(value)
    }
}

/// Some drivers of currents and voltages put the bits of a float where IOHID expects a number with 16 bits after the point.
/// Such a float looks like 8192 and more, unless it is zero.
fn electrical(value: f64) -> f64 {
    if value.abs() < 8192.0 {
        return value;
    }
    let bits = (value * 65536.0) as i64;
    i32::try_from(bits).map_or(f64::NAN, |bits| f32::from_bits(bits.cast_unsigned()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_float_in_the_place_of_a_fixed_point_is_seen() {
        let misread = |value: f32| f64::from(value.to_bits().cast_signed()) / 65536.0;
        assert!(misread(1.8) > 16_000.0);
        for value in [1.8, 0.001, 900.0, 0.0, -0.25_f32] {
            assert_eq!(electrical(misread(value)), f64::from(value), "{value}");
        }
        assert_eq!(electrical(1.2), 1.2);
        assert!(electrical(1e9).is_nan());
    }
}
