// SPDX-License-Identifier: GPL-3.0-or-later
//! The libraries of Xen, loaded when the plugin starts. All `unsafe` of the plugin is here.
//!
//! libxenstat and not hypercalls of our own, because those carry a version number that changes with every release
//! of Xen. Loaded and not linked, so that one build runs with every release.
//!
//! The compiler cannot check the signatures below. They were read in `xenstat.h`, `xenstat.c`, `xenstore.h` and
//! the Makefiles of the two libraries, at the releases 4.11.0 to 4.22.0 and at revision `3f7532382465`
//! (4.23-unstable). The note at each function says at which of these it has this signature. `4.11+` means all of
//! them. Read them again before using a function that is not listed.

use std::ffi::{CStr, c_char, c_uint, c_ulong, c_void};
use std::fmt;
use std::ptr::NonNull;

use libloading::Library;

use crate::snapshot::{
    Disk, DiskCounters, Domain, Host, Memory, Nic, Snapshot, States, Traffic, Vcpu,
};

/// Any of the opaque structs of the two libraries.
type Raw = *mut c_void;

/// Collect vCPUs, networks, the version of Xen and disks. The same value at 4.11+.
const XENSTAT_ALL: c_uint = 0x1 | 0x2 | 0x4 | 0x8;
/// The transaction of `xs_read` that is none. The same at 4.11+.
const XBT_NULL: u32 = 0;

#[derive(Debug)]
pub enum LoadError {
    /// None of the names could be loaded. The text is what the loader said about the last one.
    Library(String),
    Symbol(String),
    /// The library is there, but cannot reach the hypervisor or xenstore.
    Open(&'static str),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Library(why) => write!(f, "cannot load the library of Xen: {why}"),
            Self::Symbol(why) => write!(f, "the library of Xen lacks a function: {why}"),
            Self::Open(what) => write!(
                f,
                "cannot initialize {what}: {}",
                std::io::Error::last_os_error()
            ),
        }
    }
}

/// Loads the first of the names that exists. Names without a slash only: the loader of a setuid program then
/// looks in the directories of the system alone.
fn open_library(names: &[String]) -> Result<Library, LoadError> {
    let mut why = String::new();
    for name in names {
        // SAFETY: the initializers of the libraries of Xen have no requirements.
        match unsafe { Library::new(name) } {
            Ok(library) => return Ok(library),
            Err(error) => why = error.to_string(),
        }
    }
    Err(LoadError::Library(why))
}

/// # Safety
/// `T` must be the type of the function of that name.
unsafe fn symbol<T: Copy>(library: &Library, name: &CStr) -> Result<T, LoadError> {
    // SAFETY: the caller vouches for `T`. The pointer is used only while the library is loaded, since both are
    // kept in the same struct.
    match unsafe { library.get::<T>(name.to_bytes_with_nul()) } {
        Ok(found) => Ok(*found),
        Err(error) => Err(LoadError::Symbol(error.to_string())),
    }
}

type Scalar = unsafe extern "C" fn(Raw) -> u64;
type Number = unsafe extern "C" fn(Raw) -> c_uint;
type Item = unsafe extern "C" fn(Raw, c_uint) -> Raw;

/// Declares the functions of libxenstat and how to find them, each under its own name.
macro_rules! xenstat_functions {
    ($($(#[$note:meta])* $name:ident: $type:ty,)*) => {
        struct StatFunctions {
            $($(#[$note])* $name: $type,)*
        }

        impl StatFunctions {
            fn find(library: &Library) -> Result<Self, LoadError> {
                Ok(Self {
                    $($name: {
                        let name = concat!("xenstat_", stringify!($name), "\0");
                        let name = CStr::from_bytes_with_nul(name.as_bytes())
                            .map_err(|error| LoadError::Symbol(error.to_string()))?;
                        // SAFETY: the type is the one of `xenstat.h`, see the head of this file.
                        unsafe { symbol::<$type>(library, name)? }
                    },)*
                })
            }
        }
    };
}

xenstat_functions! {
    /// 4.11+
    init: unsafe extern "C" fn() -> Raw,
    /// 4.11+
    uninit: unsafe extern "C" fn(Raw),
    /// 4.11+
    get_node: unsafe extern "C" fn(Raw, c_uint) -> Raw,
    /// 4.11+
    free_node: unsafe extern "C" fn(Raw),
    /// 4.11+
    node_tot_mem: Scalar,
    /// 4.11+
    node_free_mem: Scalar,
    /// 4.11+
    node_cpu_hz: Scalar,
    /// 4.11+
    node_num_cpus: Number,
    /// 4.11+
    node_num_domains: Number,
    /// 4.11+
    node_domain_by_index: Item,
    /// 4.11+
    domain_id: Number,
    /// 4.11+. The string belongs to the node.
    domain_name: unsafe extern "C" fn(Raw) -> *const c_char,
    /// 4.11+
    domain_running: Number,
    /// 4.11+
    domain_blocked: Number,
    /// 4.11+
    domain_paused: Number,
    /// 4.11+
    domain_shutdown: Number,
    /// 4.11+
    domain_crashed: Number,
    /// 4.11+
    domain_dying: Number,
    /// 4.11+
    domain_cpu_ns: Scalar,
    /// 4.11+
    domain_cur_mem: Scalar,
    /// 4.11+. All bits set for a domain without a limit.
    domain_max_mem: Scalar,
    /// 4.11+
    domain_num_vcpus: Number,
    /// 4.11+
    domain_vcpu: Item,
    /// 4.11+
    vcpu_online: Number,
    /// 4.11+
    vcpu_ns: Scalar,
    /// 4.11+
    domain_num_vbds: Number,
    /// 4.11+
    domain_vbd: Item,
    /// 4.11+
    vbd_dev: Number,
    /// 4.11+
    vbd_oo_reqs: Scalar,
    /// 4.11+
    vbd_rd_reqs: Scalar,
    /// 4.11+
    vbd_wr_reqs: Scalar,
    /// 4.11+
    vbd_rd_sects: Scalar,
    /// 4.11+
    vbd_wr_sects: Scalar,
    /// 4.11+
    domain_num_networks: Number,
    /// 4.11+
    domain_network: Item,
    /// 4.11+
    network_id: Number,
    /// 4.11+
    network_rbytes: Scalar,
    /// 4.11+
    network_rpackets: Scalar,
    /// 4.11+
    network_rerrs: Scalar,
    /// 4.11+
    network_rdrop: Scalar,
    /// 4.11+
    network_tbytes: Scalar,
    /// 4.11+
    network_tpackets: Scalar,
    /// 4.11+
    network_terrs: Scalar,
    /// 4.11+
    network_tdrop: Scalar,
}

/// An open libxenstat.
pub struct XenStat {
    call: StatFunctions,
    /// 4.13+; absent in 4.11 and 4.12, which report a disk they could not read as any other.
    vbd_error: Option<unsafe extern "C" fn(Raw) -> bool>,
    handle: NonNull<c_void>,
    /// Keeps the functions above loaded.
    _library: Library,
}

impl XenStat {
    /// `major` and `minor` are those of the running hypervisor: the library must be the one made for it.
    pub fn load(major: u32, minor: u32) -> Result<Self, LoadError> {
        // The library of 4.11 still has the number 0 in its name.
        let mut names = vec![format!("libxenstat.so.{major}.{minor}")];
        if (major, minor) == (4, 11) {
            names.push("libxenstat.so.0".to_owned());
        }
        let library = open_library(&names)?;
        let call = StatFunctions::find(&library)?;
        // SAFETY: the type is the one of `xenstat.h` at 4.13+.
        let vbd_error = unsafe { symbol(&library, c"xenstat_vbd_error") }.ok();
        // SAFETY: `xenstat_init` takes nothing.
        let handle = NonNull::new(unsafe { (call.init)() }).ok_or(LoadError::Open("libxenstat"))?;
        Ok(Self {
            call,
            vbd_error,
            handle,
            _library: library,
        })
    }

    /// Reads all of the host and copies it out. `uuid_of` is asked for each domain by its number.
    /// `None` when the library fails, which it does for the whole host if one part cannot be read.
    pub fn snapshot(&mut self, mut uuid_of: impl FnMut(u32) -> Option<String>) -> Option<Snapshot> {
        // SAFETY: the handle is open.
        let node =
            NonNull::new(unsafe { (self.call.get_node)(self.handle.as_ptr(), XENSTAT_ALL) })?;
        let node = Node {
            call: &self.call,
            ptr: node,
        };
        let (call, n) = (&self.call, node.ptr.as_ptr());

        // SAFETY: `n` is a node that lives until `node` drops at the end of this function. So do the domains, vCPUs,
        // disks and networks, which point into it. Each index is below the count that the library gave, and a
        // NULL is checked before use.
        unsafe {
            let host = Host {
                cpus: (call.node_num_cpus)(n),
                cpu_hz: (call.node_cpu_hz)(n),
                total_memory: (call.node_tot_mem)(n),
                free_memory: (call.node_free_mem)(n),
            };
            let count = (call.node_num_domains)(n);
            let mut domains = Vec::with_capacity(count as usize);
            for index in 0..count {
                let d = (call.node_domain_by_index)(n, index);
                if !d.is_null() {
                    let id = (call.domain_id)(d);
                    domains.push(self.domain(d, id, uuid_of(id)));
                }
            }
            Some(Snapshot { host, domains })
        }
    }

    /// # Safety
    /// `d` must be a domain of a node that is not freed yet.
    unsafe fn domain(&self, d: Raw, id: u32, uuid: Option<String>) -> Domain {
        let call = &self.call;
        // SAFETY: as the caller promises; the items of a domain live as long as its node.
        unsafe {
            let name = (call.domain_name)(d);
            let maximum = (call.domain_max_mem)(d);
            Domain {
                id,
                name: if name.is_null() {
                    Vec::new()
                } else {
                    CStr::from_ptr(name).to_bytes().to_vec()
                },
                uuid,
                states: States {
                    running: (call.domain_running)(d) != 0,
                    blocked: (call.domain_blocked)(d) != 0,
                    paused: (call.domain_paused)(d) != 0,
                    shutdown: (call.domain_shutdown)(d) != 0,
                    crashed: (call.domain_crashed)(d) != 0,
                    dying: (call.domain_dying)(d) != 0,
                },
                cpu_ns: (call.domain_cpu_ns)(d),
                memory: Memory {
                    current: (call.domain_cur_mem)(d),
                    maximum: (maximum != u64::MAX).then_some(maximum),
                },
                vcpus: items(d, call.domain_num_vcpus, call.domain_vcpu, |v| Vcpu {
                    online: (call.vcpu_online)(v) != 0,
                    ns: (call.vcpu_ns)(v),
                }),
                disks: items(d, call.domain_num_vbds, call.domain_vbd, |v| {
                    let failed = self.vbd_error.is_some_and(|error| error(v));
                    Disk {
                        device: (call.vbd_dev)(v),
                        counters: (!failed).then(|| DiskCounters {
                            out_of_requests: (call.vbd_oo_reqs)(v),
                            read_requests: (call.vbd_rd_reqs)(v),
                            write_requests: (call.vbd_wr_reqs)(v),
                            read_sectors: (call.vbd_rd_sects)(v),
                            write_sectors: (call.vbd_wr_sects)(v),
                        }),
                    }
                }),
                nics: items(d, call.domain_num_networks, call.domain_network, |v| Nic {
                    number: (call.network_id)(v),
                    received: Traffic {
                        bytes: (call.network_rbytes)(v),
                        packets: (call.network_rpackets)(v),
                        errors: (call.network_rerrs)(v),
                        drops: (call.network_rdrop)(v),
                    },
                    sent: Traffic {
                        bytes: (call.network_tbytes)(v),
                        packets: (call.network_tpackets)(v),
                        errors: (call.network_terrs)(v),
                        drops: (call.network_tdrop)(v),
                    },
                }),
            }
        }
    }
}

impl Drop for XenStat {
    fn drop(&mut self) {
        // SAFETY: the handle is open, and no node of it is left: they live only inside of `snapshot`.
        unsafe { (self.call.uninit)(self.handle.as_ptr()) }
    }
}

/// # Safety
/// `count` and `item` must be a matching pair of libxenstat for the domain `d`, and `read` must take its items.
unsafe fn items<T>(d: Raw, count: Number, item: Item, mut read: impl FnMut(Raw) -> T) -> Vec<T> {
    // SAFETY: as the caller promises.
    unsafe {
        (0..count(d))
            .map(|index| item(d, index))
            .filter(|found| !found.is_null())
            .map(&mut read)
            .collect()
    }
}

struct Node<'a> {
    call: &'a StatFunctions,
    ptr: NonNull<c_void>,
}

impl Drop for Node<'_> {
    fn drop(&mut self) {
        // SAFETY: the node came from `get_node` and is freed once.
        unsafe { (self.call.free_node)(self.ptr.as_ptr()) }
    }
}

/// An open connection to xenstore.
pub struct XenStore {
    /// 4.11+
    read: unsafe extern "C" fn(Raw, u32, *const c_char, *mut c_uint) -> *mut c_void,
    /// 4.11+
    close: unsafe extern "C" fn(Raw),
    handle: NonNull<c_void>,
    _library: Library,
}

impl XenStore {
    pub fn load() -> Result<Self, LoadError> {
        // Number 4 since 4.16, 3.0 before.
        let library = open_library(&[
            "libxenstore.so.4".to_owned(),
            "libxenstore.so.3.0".to_owned(),
        ])?;
        // SAFETY: the types are those of `xenstore.h` at 4.11+.
        let (open, read, close) = unsafe {
            (
                symbol::<unsafe extern "C" fn(c_ulong) -> Raw>(&library, c"xs_open")?,
                symbol(&library, c"xs_read")?,
                symbol(&library, c"xs_close")?,
            )
        };
        // SAFETY: no flags are a valid argument.
        let handle = NonNull::new(unsafe { open(0) }).ok_or(LoadError::Open("xenstore"))?;
        Ok(Self {
            read,
            close,
            handle,
            _library: library,
        })
    }

    /// The value of a node, or `None` if it cannot be read.
    pub fn read(&mut self, path: &CStr) -> Option<Vec<u8>> {
        let mut length: c_uint = 0;
        // SAFETY: the handle is open, the path ends with NUL, and the length has room for the result.
        let value =
            unsafe { (self.read)(self.handle.as_ptr(), XBT_NULL, path.as_ptr(), &mut length) };
        let value = NonNull::new(value)?;
        // SAFETY: the library returns `length` bytes that we own and must give to `free`.
        unsafe {
            let copy =
                std::slice::from_raw_parts(value.as_ptr().cast::<u8>(), length as usize).to_vec();
            libc::free(value.as_ptr());
            Some(copy)
        }
    }
}

impl Drop for XenStore {
    fn drop(&mut self) {
        // SAFETY: the handle is open and closed once.
        unsafe { (self.close)(self.handle.as_ptr()) }
    }
}
