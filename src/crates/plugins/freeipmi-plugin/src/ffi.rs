// SPDX-License-Identifier: GPL-3.0-or-later
//! `libipmimonitoring` of FreeIPMI, loaded when the program starts, behind a safe interface. All `unsafe` of this
//! program is here.
//!
//! It is loaded and not linked, so that the build needs no FreeIPMI, and a host without it gets a clear message.
//!
//! The declarations follow `ipmi_monitoring.h` of FreeIPMI 1.1.7, 1.2.9, 1.3.4, 1.4.11, 1.5.7, 1.6.15 and 1.6.17, which
//! agree in every function and structure used here, and in every value but one: the workaround `NO_AUTH_CODE_CHECK`
//! (0x20) is not in 1.1.7, it came with 1.2.9. The library is `libipmimonitoring.so.6` since 1.5 and `.so.5` before. Another major version has another soname and is not loaded.
//!
//! A setuid program ignores `LD_LIBRARY_PATH`, also in `dlopen`, so the caller cannot bring a library of its own.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_uint, c_void},
    ptr::{self, NonNull},
};

use libloading::Library;

use crate::bmc::{Reading, State, Value, reading_type};

const SONAMES: [&str; 2] = ["libipmimonitoring.so.6", "libipmimonitoring.so.5"];

/// `enum ipmi_monitoring_flags`.
const INIT_DEBUG: c_uint = 0x01;
const INIT_DEBUG_PACKETS: c_uint = 0x02;

type Ctx = *mut c_void;
type Callback = Option<unsafe extern "C" fn(Ctx, *mut c_void) -> c_int>;

/// `struct ipmi_monitoring_ipmi_config`.
#[repr(C)]
struct Config {
    driver_type: c_int,
    disable_auto_probe: c_int,
    driver_address: c_uint,
    register_spacing: c_uint,
    driver_device: *mut c_char,
    protocol_version: c_int,
    username: *mut c_char,
    password: *mut c_char,
    k_g: *mut u8,
    k_g_len: c_uint,
    privilege_level: c_int,
    authentication_type: c_int,
    cipher_suite_id: c_int,
    session_timeout_len: c_int,
    retransmission_timeout_len: c_int,
    workaround_flags: c_uint,
}

/// What of the configuration of a connection this program can set. The rest stays at the defaults of the library.
#[derive(Clone, Debug, Default)]
pub struct Connection {
    /// None asks the controller of this host.
    pub hostname: Option<CString>,
    pub username: CString,
    pub password: CString,
    /// The interface inside of the host; None lets the library find it.
    pub driver_type: Option<i32>,
    /// Of the LAN interface.
    pub protocol_version: Option<i32>,
    pub workaround_flags: u32,
}

type ReadBy = unsafe extern "C" fn(
    Ctx,
    *const c_char,
    *mut Config,
    c_uint,
    *mut c_uint,
    c_uint,
    Callback,
    *mut c_void,
) -> c_int;
type SetText = unsafe extern "C" fn(Ctx, *const c_char) -> c_int;
type GetInt = unsafe extern "C" fn(Ctx) -> c_int;

macro_rules! symbols {
    ($($field:ident: $kind:ty = $name:literal,)*) => {
        struct Symbols { $($field: $kind,)* }

        impl Symbols {
            fn find(library: &Library) -> Result<Self, libloading::Error> {
                // SAFETY: each type is the declaration of the function in the header
                unsafe { Ok(Self { $($field: *library.get::<$kind>(concat!($name, "\0").as_bytes())?,)* }) }
            }
        }
    };
}

symbols! {
    init: unsafe extern "C" fn(c_uint, *mut c_int) -> c_int = "ipmi_monitoring_init",
    strerror: unsafe extern "C" fn(c_int) -> *mut c_char = "ipmi_monitoring_ctx_strerror",
    create: unsafe extern "C" fn() -> Ctx = "ipmi_monitoring_ctx_create",
    destroy: unsafe extern "C" fn(Ctx) = "ipmi_monitoring_ctx_destroy",
    errormsg: unsafe extern "C" fn(Ctx) -> *mut c_char = "ipmi_monitoring_ctx_errormsg",
    cache_directory: SetText = "ipmi_monitoring_ctx_sdr_cache_directory",
    cache_filenames: SetText = "ipmi_monitoring_ctx_sdr_cache_filenames",
    sensor_config: SetText = "ipmi_monitoring_ctx_sensor_config_file",
    sel_config: SetText = "ipmi_monitoring_ctx_sel_config_file",
    sensors: ReadBy = "ipmi_monitoring_sensor_readings_by_record_id",
    events: ReadBy = "ipmi_monitoring_sel_by_record_id",
    next: GetInt = "ipmi_monitoring_sensor_iterator_next",
    record_id: GetInt = "ipmi_monitoring_sensor_read_record_id",
    number: GetInt = "ipmi_monitoring_sensor_read_sensor_number",
    sensor_type: GetInt = "ipmi_monitoring_sensor_read_sensor_type",
    name: unsafe extern "C" fn(Ctx) -> *mut c_char = "ipmi_monitoring_sensor_read_sensor_name",
    state: GetInt = "ipmi_monitoring_sensor_read_sensor_state",
    units: GetInt = "ipmi_monitoring_sensor_read_sensor_units",
    reading_type: GetInt = "ipmi_monitoring_sensor_read_sensor_reading_type",
    reading: unsafe extern "C" fn(Ctx) -> *mut c_void = "ipmi_monitoring_sensor_read_sensor_reading",
}

/// The loaded library. It is never unloaded: it keeps state of its own, and of the libraries under it.
pub struct Ipmi {
    symbols: Symbols,
}

/// Copies a text of the library.
///
/// # Safety
/// `text` is NULL or a C string that stays valid during the call.
unsafe fn owned(text: *const c_char) -> Option<String> {
    // SAFETY: not NULL, and a C string by the contract of this function
    (!text.is_null()).then(|| {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    })
}

impl Ipmi {
    /// Loads and initializes the library. `debug` makes it dump what it sends and receives to stderr.
    pub fn load(debug: bool) -> Result<&'static Self, LoadError> {
        let mut failures = Vec::new();
        let library = SONAMES
            .iter()
            .find_map(|name| {
                // SAFETY: loading runs the constructors of FreeIPMI and libgcrypt, which have no conditions
                unsafe { Library::new(name) }
                    .map_err(|error| failures.push(error.to_string()))
                    .ok()
            })
            .ok_or_else(|| LoadError::Missing(failures.join("; ")))?;
        let symbols =
            Symbols::find(&library).map_err(|error| LoadError::Missing(error.to_string()))?;
        std::mem::forget(library);
        let ipmi = Box::leak(Box::new(Self { symbols }));

        let flags = if debug {
            INIT_DEBUG | INIT_DEBUG_PACKETS
        } else {
            0
        };
        let mut code = 0;
        // SAFETY: called once, before any other thread uses the library
        if unsafe { (ipmi.symbols.init)(flags, &mut code) } < 0 {
            // SAFETY: returns a static string for any number
            let why = unsafe { owned((ipmi.symbols.strerror)(code)) };
            return Err(LoadError::Init(why.unwrap_or_default()));
        }
        Ok(ipmi)
    }

    /// A context for one read. Contexts of different threads are independent.
    pub fn context(&'static self) -> Result<Context, String> {
        // SAFETY: the library is initialized
        NonNull::new(unsafe { (self.symbols.create)() })
            .map(|ctx| Context { ipmi: self, ctx })
            .ok_or_else(|| "ipmi_monitoring_ctx_create() failed".to_owned())
    }
}

#[derive(Debug)]
pub enum LoadError {
    /// The library, or a function of it, is not there.
    Missing(String),
    Init(String),
}

/// `ipmi_monitoring_ctx_t`: one conversation with a controller.
pub struct Context {
    ipmi: &'static Ipmi,
    ctx: NonNull<c_void>,
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: made by ctx_create, destroyed once
        unsafe { (self.ipmi.symbols.destroy)(self.ctx.as_ptr()) }
    }
}

fn pointer(text: Option<&CStr>) -> *const c_char {
    text.map_or(ptr::null(), CStr::as_ptr)
}

impl Context {
    fn error(&self, what: &str) -> String {
        // SAFETY: the context is valid; the message is copied before the next call
        let why = unsafe { owned((self.ipmi.symbols.errormsg)(self.ctx.as_ptr())) };
        format!("{what}: {}", why.unwrap_or_default())
    }

    fn set(&mut self, function: SetText, text: Option<&CStr>, what: &str) -> Result<(), String> {
        // SAFETY: a valid context and a C string or NULL, which the library copies
        if unsafe { function(self.ctx.as_ptr(), pointer(text)) } < 0 {
            return Err(self.error(what));
        }
        Ok(())
    }

    /// Where the descriptions of the sensors are kept, and the pattern of the file name.
    pub fn sdr_cache(&mut self, directory: &CStr, filenames: &CStr) -> Result<(), String> {
        let symbols = &self.ipmi.symbols;
        let (set_directory, set_filenames) = (symbols.cache_directory, symbols.cache_filenames);
        self.set(set_directory, Some(directory), "SDR cache directory")?;
        self.set(set_filenames, Some(filenames), "SDR cache file names")
    }

    /// The rules of sensor states. It must be called also without a file, or only built-in rules are used.
    pub fn sensor_config(&mut self, file: Option<&CStr>) -> Result<(), String> {
        let function = self.ipmi.symbols.sensor_config;
        self.set(function, file, "sensor configuration file")
    }

    /// The same for the events.
    pub fn sel_config(&mut self, file: Option<&CStr>) -> Result<(), String> {
        let function = self.ipmi.symbols.sel_config;
        self.set(function, file, "SEL configuration file")
    }

    /// Asks the controller for all records of a kind. Returns their number.
    fn read_all(
        &mut self,
        function: ReadBy,
        to: &Connection,
        flags: u32,
        what: &str,
    ) -> Result<u32, String> {
        // the library takes `char *`: it gets buffers of its own
        let mut username = to.username.as_bytes_with_nul().to_vec();
        let mut password = to.password.as_bytes_with_nul().to_vec();
        let mut config = Config {
            driver_type: to.driver_type.unwrap_or(-1),
            disable_auto_probe: 0,
            driver_address: 0,
            register_spacing: 0,
            driver_device: ptr::null_mut(),
            protocol_version: to.protocol_version.unwrap_or(-1),
            username: username.as_mut_ptr().cast(),
            password: password.as_mut_ptr().cast(),
            k_g: ptr::null_mut(),
            k_g_len: 0,
            privilege_level: -1,
            authentication_type: -1,
            cipher_suite_id: -1,
            session_timeout_len: 0,
            retransmission_timeout_len: 0,
            workaround_flags: to.workaround_flags,
        };
        // SAFETY: the context is valid; the configuration and its strings live during the call, which keeps no pointer to
        // them; no record ids and no callback are given
        let count = unsafe {
            function(
                self.ctx.as_ptr(),
                pointer(to.hostname.as_deref()),
                &mut config,
                flags,
                ptr::null_mut(),
                0,
                None,
                ptr::null_mut(),
            )
        };
        u32::try_from(count).map_err(|_| self.error(what))
    }

    pub fn event_count(&mut self, to: &Connection, flags: u32) -> Result<u32, String> {
        self.read_all(
            self.ipmi.symbols.events,
            to,
            flags,
            "cannot read the event log",
        )
    }

    pub fn sensors(&mut self, to: &Connection, flags: u32) -> Result<Vec<Reading>, String> {
        let symbols = &self.ipmi.symbols;
        let count = self.read_all(symbols.sensors, to, flags, "cannot read the sensors")?;
        let ctx = self.ctx.as_ptr();
        let get = |function: GetInt, what: &str| {
            // SAFETY: a valid context whose iterator is on a record
            let value = unsafe { function(ctx) };
            (value >= 0)
                .then_some(value)
                .ok_or_else(|| self.error(what))
        };

        let mut readings = Vec::new();
        for _ in 0..count {
            let record_id = get(symbols.record_id, "record id")?;
            let number = get(symbols.number, "sensor number")?;
            let sensor_type = get(symbols.sensor_type, "sensor type")?;
            // SAFETY: the name belongs to the record under the iterator, and is copied at once
            let name =
                unsafe { owned((symbols.name)(ctx)) }.ok_or_else(|| self.error("sensor name"))?;
            let state = State::from_code(get(symbols.state, "sensor state")?);
            let units = get(symbols.units, "sensor units")?;
            let kind = get(symbols.reading_type, "reading type")?;
            // SAFETY: NULL, or a pointer to a value of the reading type, valid while the iterator stays
            let value = unsafe { value_at((symbols.reading)(ctx), kind) };
            readings.push(Reading {
                record_id,
                number,
                sensor_type,
                name,
                state,
                units,
                reading_type: kind,
                value,
            });
            // SAFETY: a valid context; past the last record it only says so
            unsafe { (symbols.next)(ctx) };
        }
        Ok(readings)
    }
}

/// # Safety
/// `at` is NULL or points to the type that the header gives for the reading type `kind`.
unsafe fn value_at(at: *const c_void, kind: i32) -> Option<Value> {
    if at.is_null() {
        return None;
    }
    // SAFETY: the type of the pointee follows from `kind`; unaligned reads need no alignment
    unsafe {
        match kind {
            reading_type::BOOL => Some(Value::Bool(ptr::read_unaligned(at.cast()))),
            reading_type::UNSIGNED => Some(Value::Unsigned(ptr::read_unaligned(at.cast()))),
            reading_type::DOUBLE => Some(Value::Real(ptr::read_unaligned(at.cast()))),
            _ => None,
        }
    }
}

/// Replaces the text that `ps` shows for this process.
#[cfg(target_os = "freebsd")]
pub fn set_process_title(title: &CStr) {
    // SAFETY: the format takes one string. The leading `-` stops the program name from being put before it
    unsafe { libc::setproctitle(c"-%s".as_ptr(), title.as_ptr()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_configuration_is_laid_out_as_in_c() {
        // sizeof(struct ipmi_monitoring_ipmi_config) on LP64
        assert_eq!(std::mem::size_of::<Config>(), 88);
        assert_eq!(std::mem::offset_of!(Config, protocol_version), 24);
        assert_eq!(std::mem::offset_of!(Config, workaround_flags), 80);
    }

    #[test]
    fn values_are_read_by_their_type() {
        let real = 96.5f64;
        let unsigned = 7u32;
        // SAFETY: each pointer has the type that its reading type names
        unsafe {
            assert_eq!(
                value_at(ptr::from_ref(&real).cast(), 2),
                Some(Value::Real(96.5))
            );
            assert_eq!(
                value_at(ptr::from_ref(&unsigned).cast(), 1),
                Some(Value::Unsigned(7))
            );
            assert_eq!(value_at(ptr::null(), 2), None);
            assert_eq!(value_at(ptr::from_ref(&unsigned).cast(), 0xFF), None);
        }
    }
}
