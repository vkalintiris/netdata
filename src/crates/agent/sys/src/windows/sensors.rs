// SPDX-License-Identifier: GPL-3.0-or-later
//! The Sensor API. It is COM, and `windows-sys` has no interfaces: their tables are written here, with the methods that
//! are called and room for the others.

use std::ffi::c_void;
use std::io;
use std::marker::PhantomData;
use std::ptr::{self, NonNull};

use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, PROPERTYKEY, RPC_E_CHANGED_MODE};
use windows_sys::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Variant::{VT_BOOL, VT_LPWSTR, VT_R4, VT_R8, VT_UI4};
use windows_sys::core::{GUID, HRESULT};

use super::text::from_pointer;

const SENSOR_MANAGER: GUID = GUID::from_u128(0x77a1c827_fcd2_4689_8915_9d613cc5fa3e);
const ISENSOR_MANAGER: GUID = GUID::from_u128(0xbd77db67_45a8_42dc_8d00_6dcf15f8377a);
const EVERY_CATEGORY: GUID = GUID::from_u128(0xc317c286_c468_4288_9975_d4c4587c442c);

/// What a field of a sensor has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SensorValue {
    Unsigned(u32),
    Float(f64),
    Bool(bool),
}

/// The start of every table.
#[repr(C)]
struct Unknown {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct ManagerTable {
    unknown: Unknown,
    by_category: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct CollectionTable {
    unknown: Unknown,
    at: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
    count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
}

#[repr(C)]
struct SensorTable {
    unknown: Unknown,
    id: unsafe extern "system" fn(*mut c_void, *mut GUID) -> HRESULT,
    category: usize,
    kind: usize,
    friendly_name: usize,
    property:
        unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> HRESULT,
    properties: usize,
    supported_fields: usize,
    set_properties: usize,
    supports_field: usize,
    state: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    data: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct ReportTable {
    unknown: Unknown,
    timestamp: usize,
    value: unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> HRESULT,
}

/// One reference to an object with the table `T`. The pointer keeps it, and all that holds it, on its thread.
struct Interface<T>(NonNull<*const T>);

impl<T> Interface<T> {
    /// What a call gave through an out parameter.
    ///
    /// # Safety
    ///
    /// When the call succeeded and `object` is not null, it is a reference to an object with the table `T`, which is
    /// the caller's to release.
    unsafe fn new(result: HRESULT, object: *mut c_void) -> io::Result<Self> {
        check_hresult(result)?;
        let object = NonNull::new(object.cast::<*const T>());
        object
            .map(Self)
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
    fn this(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }
    fn table(&self) -> &T {
        // SAFETY: the object is alive while this holds its reference, and starts with its table
        unsafe { &**self.0.as_ptr() }
    }
}

impl<T> Drop for Interface<T> {
    fn drop(&mut self) {
        // SAFETY: every table starts as `Unknown`, and this reference is released once
        unsafe {
            let unknown = &*(*self.0.as_ptr()).cast::<Unknown>();
            (unknown.release)(self.this());
        }
    }
}

fn check_hresult(result: HRESULT) -> io::Result<()> {
    if result >= 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result))
    }
}

/// COM on this thread, until the drop.
struct Apartment {
    uninitializes: bool,
    thread: PhantomData<*const ()>,
}

impl Apartment {
    fn join() -> io::Result<Self> {
        // SAFETY: the first argument is reserved
        let result = unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32) };
        // someone else set this thread up in another way; COM can be used, and is not ours to end
        if result != RPC_E_CHANGED_MODE {
            check_hresult(result)?;
        }
        Ok(Self {
            uninitializes: result != RPC_E_CHANGED_MODE,
            thread: PhantomData,
        })
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.uninitializes {
            // SAFETY: this thread joined, and all objects of it are released before
            unsafe { CoUninitialize() };
        }
    }
}

/// The sensors of the machine, for the thread that made it. A call may hang in a driver.
pub struct SensorManager {
    // released before the apartment ends
    manager: Interface<ManagerTable>,
    _apartment: Apartment,
}

impl SensorManager {
    pub fn new() -> io::Result<Self> {
        let apartment = Apartment::join()?;
        let mut object = ptr::null_mut();
        // SAFETY: the identifiers are constants, and the pointer is where the object goes
        let manager = unsafe {
            let result = CoCreateInstance(
                &SENSOR_MANAGER,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &ISENSOR_MANAGER,
                &raw mut object,
            );
            Interface::new(result, object)?
        };
        Ok(Self {
            manager,
            _apartment: apartment,
        })
    }

    /// All that are there now.
    pub fn sensors(&self) -> io::Result<Vec<Sensor<'_>>> {
        let mut object = ptr::null_mut();
        // SAFETY: the manager is alive, and the call gives a collection of its own
        let collection = unsafe {
            let result = (self.manager.table().by_category)(
                self.manager.this(),
                &EVERY_CATEGORY,
                &raw mut object,
            );
            // the answer of a machine without any sensor: HRESULT_FROM_WIN32(ERROR_NOT_FOUND)
            if result == (0x8007_0000 | ERROR_NOT_FOUND).cast_signed() {
                return Ok(Vec::new());
            }
            Interface::<CollectionTable>::new(result, object)?
        };
        let mut count = 0;
        // SAFETY: the collection is alive
        check_hresult(unsafe { (collection.table().count)(collection.this(), &raw mut count) })?;
        let sensor = |at| {
            let mut object = ptr::null_mut();
            // SAFETY: the collection is alive, and the call gives a reference of its own
            let sensor = unsafe {
                let result = (collection.table().at)(collection.this(), at, &raw mut object);
                Interface::new(result, object).ok()?
            };
            Some(Sensor {
                sensor,
                manager: PhantomData,
            })
        };
        Ok((0..count).filter_map(sensor).collect())
    }
}

/// One sensor.
pub struct Sensor<'a> {
    sensor: Interface<SensorTable>,
    manager: PhantomData<&'a SensorManager>,
}

impl<'a> Sensor<'a> {
    /// Its identifier, which stays over restarts.
    pub fn id(&self) -> io::Result<u128> {
        let mut id = GUID::from_u128(0);
        // SAFETY: the sensor is alive
        check_hresult(unsafe { (self.sensor.table().id)(self.sensor.this(), &raw mut id) })?;
        let low = u128::from(u64::from_be_bytes(id.data4));
        Ok(u128::from(id.data1) << 96
            | u128::from(id.data2) << 80
            | u128::from(id.data3) << 64
            | low)
    }

    /// `SensorState` of Windows: 0 is ready, and also the answer of a sensor that does not say.
    pub fn state(&self) -> u32 {
        let mut state = 0;
        // SAFETY: the sensor is alive
        let result = unsafe { (self.sensor.table().state)(self.sensor.this(), &raw mut state) };
        check_hresult(result)
            .ok()
            .and_then(|()| u32::try_from(state).ok())
            .unwrap_or(0)
    }

    /// A property that is a text, by its key: the GUID as it reads, and the number.
    pub fn text(&self, fmtid: u128, pid: u32) -> Option<String> {
        let property = self.sensor.table().property;
        // SAFETY: the sensor is alive, and `read` gives a variant that is empty
        Variant::read(|value| unsafe { property(self.sensor.this(), &key(fmtid, pid), value) })?
            .text()
    }

    /// The values of now.
    pub fn report(&self) -> io::Result<Report<'a>> {
        let mut object = ptr::null_mut();
        // SAFETY: the sensor is alive, and the call gives a report of its own
        let report = unsafe {
            let result = (self.sensor.table().data)(self.sensor.this(), &raw mut object);
            Interface::new(result, object)?
        };
        Ok(Report {
            report,
            manager: PhantomData,
        })
    }
}

/// What a sensor measured at one moment.
pub struct Report<'a> {
    report: Interface<ReportTable>,
    manager: PhantomData<&'a SensorManager>,
}

impl Report<'_> {
    /// None when the report does not have the field.
    pub fn value(&self, fmtid: u128, pid: u32) -> Option<SensorValue> {
        let value = self.report.table().value;
        // SAFETY: the report is alive, and `read` gives a variant that is empty
        Variant::read(|out| unsafe { value(self.report.this(), &key(fmtid, pid), out) })?.value()
    }
}

fn key(fmtid: u128, pid: u32) -> PROPERTYKEY {
    PROPERTYKEY {
        fmtid: GUID::from_u128(fmtid),
        pid,
    }
}

/// A `PROPVARIANT` that a call filled.
struct Variant(PROPVARIANT);

impl Drop for Variant {
    fn drop(&mut self) {
        // SAFETY: it is empty or was filled by the system, and is cleared once
        unsafe { PropVariantClear(&raw mut self.0) };
    }
}

impl Variant {
    fn read(fill: impl FnOnce(*mut PROPVARIANT) -> HRESULT) -> Option<Self> {
        let mut variant = Self(PROPVARIANT::default());
        let result = fill(&raw mut variant.0);
        check_hresult(result).is_ok().then_some(variant)
    }

    fn value(&self) -> Option<SensorValue> {
        // SAFETY: `vt` says which member was written
        unsafe {
            let variant = &self.0.Anonymous.Anonymous;
            let value = &variant.Anonymous;
            match variant.vt {
                VT_UI4 => Some(SensorValue::Unsigned(value.ulVal)),
                VT_R4 => Some(SensorValue::Float(value.fltVal.into())),
                VT_R8 => Some(SensorValue::Float(value.dblVal)),
                VT_BOOL => Some(SensorValue::Bool(value.boolVal != 0)),
                _ => None,
            }
        }
    }

    fn text(&self) -> Option<String> {
        // SAFETY: `vt` says that the member is a text, which ends in zero and lives as long as the variant
        unsafe {
            let variant = &self.0.Anonymous.Anonymous;
            (variant.vt == VT_LPWSTR).then(|| from_pointer(variant.Anonymous.pwszVal))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sensors_of_a_machine_with_or_without_any() {
        // a server may have no sensor platform at all
        let Ok(manager) = SensorManager::new() else {
            return;
        };
        for sensor in manager.sensors().unwrap() {
            assert!(sensor.id().unwrap() > 0);
        }
    }
}
