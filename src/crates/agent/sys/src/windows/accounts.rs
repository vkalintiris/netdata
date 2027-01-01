// SPDX-License-Identifier: GPL-3.0-or-later
//! The names of users and groups, and the rights of this process.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_NOT_ALL_ASSIGNED, HANDLE};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LUID_AND_ATTRIBUTES, LookupAccountSidW,
    LookupPrivilegeValueW, PSID, SE_DEBUG_NAME, SE_PRIVILEGE_ENABLED, SE_SECURITY_NAME,
    TOKEN_ACCESS_MASK, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::core::PCWSTR;

use super::text::until_zero;
use crate::sid::Sid;

/// The name of a user, a group or a service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    /// The machine, its domain, or `NT AUTHORITY` and the like; empty for some groups.
    pub domain: String,
    pub name: String,
}

impl Sid {
    /// The id at an address that a call of Windows gave. `None` when there is none.
    ///
    /// # Safety
    ///
    /// The address is null or that of a whole id.
    pub unsafe fn from_pointer(sid: PSID) -> Option<Self> {
        let sid = sid.cast::<u8>().cast_const();
        if sid.is_null() {
            return None;
        }
        // SAFETY: an id has at least 8 bytes, and the second says how many numbers of 4 bytes follow
        let bytes = unsafe {
            let count = usize::from(*sid.add(1));
            std::slice::from_raw_parts(sid, 8 + count * 4)
        };
        Self::from_bytes(bytes)
    }
}

/// The name that belongs to an id. Ask once for each: for a user of a domain it can ask another machine and take many
/// seconds, so never on a thread that others wait for. It fails for an id that nobody has any more.
pub fn account_of(sid: &Sid) -> io::Result<Account> {
    // the longest names are 256 and 255 characters
    let (mut name, mut domain) = ([0u16; 512], [0u16; 512]);
    let (mut name_size, mut domain_size) = (name.len() as u32, domain.len() as u32);
    let mut kind = 0;
    // SAFETY: the id is whole, its bytes need no alignment, and the buffers have the sizes that are given
    let result = unsafe {
        LookupAccountSidW(
            ptr::null(),
            sid.as_bytes().as_ptr().cast_mut().cast(),
            name.as_mut_ptr(),
            &raw mut name_size,
            domain.as_mut_ptr(),
            &raw mut domain_size,
            &raw mut kind,
        )
    };
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(Account {
            domain: until_zero(&domain),
            name: until_zero(&name),
        }),
    }
}

/// # Safety
///
/// `process` is the handle of a process that may be asked.
unsafe fn token_of(process: HANDLE, access: TOKEN_ACCESS_MASK) -> io::Result<OwnedHandle> {
    let mut token = ptr::null_mut();
    // SAFETY: the caller vouches for the process, and there is room for the handle
    match unsafe { OpenProcessToken(process, access, &raw mut token) } {
        0 => Err(io::Error::last_os_error()),
        // SAFETY: the handle is new, and nobody else has it
        _ => Ok(unsafe { OwnedHandle::from_raw_handle(token) }),
    }
}

/// Who runs a process.
///
/// # Safety
///
/// `process` is the handle of a process that may be asked.
pub(crate) unsafe fn user_of(process: HANDLE) -> io::Result<Sid> {
    // SAFETY: the caller vouches for it
    let token = unsafe { token_of(process, TOKEN_QUERY) }?;
    // the structure and the largest id behind it, aligned
    let mut buffer = [0u64; 16];
    let mut size = 0;
    // SAFETY: the token is open, and the buffer has the size that is given
    let result = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &raw mut size,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call wrote the structure, and the id that it points to lies behind it
    let sid = unsafe { Sid::from_pointer((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid) };
    sid.ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// Lets this process look at those of all users, if its own user may have that right: SYSTEM and administrators.
pub fn enable_debug_privilege() -> io::Result<()> {
    enable_privilege(SE_DEBUG_NAME)
}

/// Lets this process read the event log `Security`, if its own user may have that right: SYSTEM and administrators.
pub fn enable_security_privilege() -> io::Result<()> {
    enable_privilege(SE_SECURITY_NAME)
}

/// `name` is one of the constants `SE_*_NAME`.
fn enable_privilege(name: PCWSTR) -> io::Result<()> {
    let mut privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Attributes: SE_PRIVILEGE_ENABLED,
            ..Default::default()
        }],
    };
    let [privilege] = &mut privileges.Privileges;
    // SAFETY: the callers above give constants of Windows, and there is room for the number
    if unsafe { LookupPrivilegeValueW(ptr::null(), name, &raw mut privilege.Luid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle stands for this process
    let token = unsafe { token_of(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES) }?;
    // SAFETY: the token is open, and the structure has the one privilege that it tells of
    let result = unsafe {
        AdjustTokenPrivileges(
            token.as_raw_handle(),
            0,
            &raw const privileges,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    // it also succeeds when it did nothing
    let error = io::Error::last_os_error();
    let refused = error.raw_os_error() == Some(ERROR_NOT_ALL_ASSIGNED.cast_signed());
    if result == 0 || refused {
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_ids_have_names() {
        let system = Sid::from_bytes(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]).unwrap();
        // the names are in the language of the machine
        let account = account_of(&system).unwrap();
        assert!(!account.name.is_empty() && !account.domain.is_empty());
        let nobody = Sid::from_bytes(&[1, 1, 0, 0, 0, 0, 0, 99, 1, 0, 0, 0]).unwrap();
        assert!(account_of(&nobody).is_err());
        // SAFETY: the bytes are a whole id
        let same = unsafe { Sid::from_pointer(system.as_bytes().as_ptr().cast_mut().cast()) };
        assert_eq!(same, Some(system));
    }
}
