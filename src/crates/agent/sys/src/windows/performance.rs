// SPDX-License-Identifier: GPL-3.0-or-later
//! The performance counters as the registry gives them. The crate `nd-perfdata` reads the bytes.

use std::fmt::Write;
use std::io;
use std::ptr;
use std::sync::{PoisonError, RwLock};

use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::Globalization::{
    GetThreadPreferredUILanguages, MUI_LANGUAGE_NAME, MUI_THREAD_LANGUAGES,
    SetThreadPreferredUILanguages,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, HKEY_PERFORMANCE_DATA, RRF_RT_REG_MULTI_SZ, RegCloseKey, RegGetValueW,
    RegQueryValueExW,
};

use super::text::wide;

/// Whoever reads counters shares it. Closing the key, which unloads the providers, takes it alone.
static PROVIDERS: RwLock<()> = RwLock::new(());

/// More than all counters of a large machine. A provider that always asks for more would never let the loop end.
const LARGEST: usize = 256 << 20;

/// Reads a block with the counters of some objects, given by their numbers in [`perf_names`], in place of what is in
/// `buffer`. Keep the buffer: how much is needed shows only by trying. The block lacks the objects that the machine does
/// not have, and can have more than those that were asked for.
pub fn perf_data(objects: &[u32], buffer: &mut Vec<u8>) -> io::Result<()> {
    let mut query = String::new();
    for object in objects {
        // writing to a text does not fail
        let _ = write!(query, "{object} ");
    }
    // without a number Windows would give all that it has
    if query.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let query = wide(query.trim_end())?;
    let _shared = PROVIDERS.read().unwrap_or_else(PoisonError::into_inner);
    buffer.clear();
    buffer.reserve(64 << 10);
    loop {
        let mut size = u32::try_from(buffer.capacity()).unwrap_or(u32::MAX);
        // SAFETY: the query ends in zero, and the buffer has room for `size` bytes
        let result = unsafe {
            RegQueryValueExW(
                HKEY_PERFORMANCE_DATA,
                query.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                buffer.as_mut_ptr(),
                &raw mut size,
            )
        };
        match result {
            ERROR_SUCCESS => {
                // SAFETY: the call wrote `size` bytes
                unsafe { buffer.set_len(size as usize) };
                return Ok(());
            }
            // it does not say how much it needs
            ERROR_MORE_DATA if buffer.capacity() < LARGEST => {
                buffer.reserve(buffer.capacity() * 2);
            }
            error => return Err(io::Error::from_raw_os_error(error.cast_signed())),
        }
    }
}

/// The numbers and English names of all objects and counters: texts in UTF-16, each ending in zero.
///
/// It also lets Windows load the providers again. Without that a role installed since the first [`perf_data`] has names
/// but no counters.
pub fn perf_names() -> io::Result<Vec<u8>> {
    let names = read_names();
    // After the names, also when they failed: reading them loads the providers too, but does not count as an opening of the
    // key. Closed before, the key would be open with a count of zero, and then Windows ignores each later close and keeps
    // the providers for up to half an hour.
    let _alone = PROVIDERS.write().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: nobody reads from the key now, and the next one who does opens it again
    unsafe { RegCloseKey(HKEY_PERFORMANCE_DATA) };
    names
}

fn read_names() -> io::Result<Vec<u8>> {
    let _english = EnglishThread::start();
    let key = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Perflib\009")?;
    // `CounterDefinition`, which C reads, is another name for it that is in no list of the values
    let value = wide("Counter")?;
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        let mut size = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        // SAFETY: the names end in zero, and the buffer has `size` bytes
        let result = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_MULTI_SZ,
                ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &raw mut size,
            )
        };
        let needed = size as usize;
        match result {
            // an empty vector has an address, so this is never a question for the size alone
            ERROR_SUCCESS if needed <= buffer.len() => {
                buffer.truncate(needed);
                return Ok(buffer);
            }
            // it can have grown since the last time
            ERROR_SUCCESS | ERROR_MORE_DATA if buffer.len() < LARGEST => {
                buffer.resize(needed.max(buffer.len() * 2).max(1024), 0);
            }
            error => return Err(io::Error::from_raw_os_error(error.cast_signed())),
        }
    }
}

/// Windows can give the table for English in the language of the thread that reads it. While this exists, that is English.
struct EnglishThread {
    /// The languages that the thread had, each ending in zero, and a zero at the end.
    before: Vec<u16>,
}

impl EnglishThread {
    /// `None` when the language cannot be changed: then the names may be good all the same.
    fn start() -> Option<Self> {
        let flags = MUI_LANGUAGE_NAME | MUI_THREAD_LANGUAGES;
        let (mut count, mut size) = (0, 0);
        // SAFETY: without a buffer it only tells the size
        let known = unsafe {
            GetThreadPreferredUILanguages(flags, &raw mut count, ptr::null_mut(), &raw mut size)
        };
        if known == 0 {
            return None;
        }
        let mut before = vec![0; size as usize];
        // SAFETY: the buffer has `size` characters
        let known = unsafe {
            GetThreadPreferredUILanguages(flags, &raw mut count, before.as_mut_ptr(), &raw mut size)
        };
        if known == 0 {
            return None;
        }
        if count == 0 {
            before.clear();
        }
        let english: Vec<u16> = "en-US\0\0".encode_utf16().collect();
        set_languages(&english).then_some(Self { before })
    }
}

impl Drop for EnglishThread {
    fn drop(&mut self) {
        set_languages(&self.before);
    }
}

/// An empty list gives the thread the languages of the user.
fn set_languages(list: &[u16]) -> bool {
    let (flags, list) = if list.is_empty() {
        (0, ptr::null())
    } else {
        (MUI_LANGUAGE_NAME, list.as_ptr())
    };
    let mut count = 0;
    // SAFETY: the list is null or ends in two zeros
    unsafe { SetThreadPreferredUILanguages(flags, list, &raw mut count) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(names: &[u8], wanted: &str) -> u32 {
        let units: Vec<u16> = names
            .as_chunks()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        let text = String::from_utf16(&units).unwrap();
        let mut texts = text.split('\0');
        loop {
            let (number, name) = (texts.next().unwrap(), texts.next().unwrap());
            if name == wanted {
                return number.parse().unwrap();
            }
        }
    }

    fn objects_in(block: &[u8]) -> u32 {
        assert_eq!(
            &block[..8],
            "PERF"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        );
        u32::from_le_bytes(block[28..32].try_into().unwrap())
    }

    #[test]
    fn counters_are_read_by_english_names() {
        let names = perf_names().unwrap();
        let (system, memory) = (object(&names, "System"), object(&names, "Memory"));
        let mut buffer = Vec::new();
        perf_data(&[system, memory], &mut buffer).unwrap();
        assert!(objects_in(&buffer) >= 2);
        // the names again, while others read
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let mut buffer = Vec::new();
                    for _ in 0..20 {
                        perf_data(&[system], &mut buffer).unwrap();
                        assert!(objects_in(&buffer) >= 1);
                    }
                });
            }
            for _ in 0..3 {
                assert_eq!(object(&perf_names().unwrap(), "System"), system);
            }
        });
        assert!(perf_data(&[], &mut buffer).is_err());
    }
}
