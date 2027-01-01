// SPDX-License-Identifier: GPL-3.0-or-later
//! Performance counters through PDH, the library of Windows that its own tools use. It costs more than
//! [`super::perf_data`], and is for the sets whose values come out of the registry under the wrong counters, such as
//! `SMB Server Shares`.

use std::collections::BTreeMap;
use std::{io, ptr};

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_INVALID_DATA, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_NO_INSTANCE,
    PDH_CSTATUS_VALID_DATA, PDH_HCOUNTER, PDH_HQUERY, PDH_INVALID_DATA, PDH_MORE_DATA, PDH_NO_DATA,
    PDH_RAW_COUNTER_ITEM_W, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetRawCounterArrayW, PdhOpenQueryW,
};

use super::text::{from_pointer, wide};

/// The codes of PDH are not those of other calls, and Windows has no texts for them where the standard library looks.
fn check_pdh(status: u32, doing: &str) -> io::Result<()> {
    match status {
        ERROR_SUCCESS => Ok(()),
        status => Err(io::Error::other(format!(
            "{doing}: PDH status {status:#010x}"
        ))),
    }
}

/// The raw values of each instance, in the order in which the counters were asked for. `None` for one without a value now.
pub type PdhRows = BTreeMap<String, Vec<Option<u64>>>;

/// Some counters of all instances of an object.
#[derive(Debug)]
pub struct PdhCounters {
    query: PDH_HQUERY,
    /// `None` for a counter that this Windows does not have.
    counters: Vec<Option<PDH_HCOUNTER>>,
    /// Aligned for the items. Its last word is not told to Windows, see [`Self::values_of`].
    buffer: Vec<u64>,
}

// SAFETY: a query belongs to the process and not to a thread, and `read` takes it alone
unsafe impl Send for PdhCounters {}

impl PdhCounters {
    /// The names are the English ones. It fails when the object is not there or has none of the counters; that can change when
    /// a role is installed or its service starts. Instances can come and go later.
    pub fn open(object: &str, counters: &[&str]) -> io::Result<Self> {
        let mut query = ptr::null_mut();
        // SAFETY: null is the machine as it is now, and there is room for the handle
        check_pdh(
            unsafe { PdhOpenQueryW(ptr::null(), 0, &raw mut query) },
            "cannot open a query",
        )?;
        let mut set = Self {
            query,
            counters: Vec::new(),
            buffer: vec![0; 512],
        };
        let mut refused = Ok(());
        for counter in counters {
            let path = wide(format!(r"\{object}(*)\{counter}"))?;
            let mut handle = ptr::null_mut();
            // SAFETY: the query is open, the path ends in zero, and there is room for the handle
            let status = unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &raw mut handle) };
            let added = check_pdh(status, &format!("cannot add '{object}', '{counter}'"));
            set.counters.push(added.is_ok().then_some(handle));
            refused = refused.and(added);
        }
        if set.counters.iter().all(Option::is_none) {
            refused?;
        }
        Ok(set)
    }

    /// The values now.
    pub fn read(&mut self) -> io::Result<PdhRows> {
        // SAFETY: the query is open
        match unsafe { PdhCollectQueryData(self.query) } {
            // there is no instance now
            PDH_NO_DATA => return Ok(PdhRows::new()),
            status => check_pdh(status, "cannot read the counters")?,
        }
        let mut rows = PdhRows::new();
        let counters = std::mem::take(&mut self.counters);
        let read = counters.iter().enumerate().try_for_each(|(at, counter)| {
            let Some(counter) = *counter else {
                return Ok(());
            };
            for (name, value) in self.values_of(counter)? {
                let row = rows
                    .entry(name)
                    .or_insert_with(|| vec![None; counters.len()]);
                if let Some(place) = row.get_mut(at) {
                    *place = value;
                }
            }
            Ok(())
        });
        self.counters = counters;
        read.map(|()| rows)
    }

    fn values_of(&mut self, counter: PDH_HCOUNTER) -> io::Result<Vec<(String, Option<u64>)>> {
        const LARGEST: usize = 1 << 20;
        loop {
            // Windows Server 2012 R2 wrote a few bytes more than it was told to
            let room = self.buffer.len().saturating_sub(1) * size_of::<u64>();
            let mut size = u32::try_from(room).unwrap_or(u32::MAX);
            let mut count = 0;
            let items = self.buffer.as_mut_ptr().cast::<PDH_RAW_COUNTER_ITEM_W>();
            // SAFETY: the counter belongs to the open query, and the buffer has more than `size` bytes
            match unsafe { PdhGetRawCounterArrayW(counter, &raw mut size, &raw mut count, items) } {
                // the size that it tells is not always enough
                PDH_MORE_DATA if self.buffer.len() < LARGEST => {
                    self.buffer.resize(self.buffer.len() * 2, 0);
                }
                PDH_NO_DATA
                | PDH_INVALID_DATA
                | PDH_CSTATUS_INVALID_DATA
                | PDH_CSTATUS_NO_INSTANCE => return Ok(Vec::new()),
                status => {
                    check_pdh(status, "cannot read a counter")?;
                    // SAFETY: the call wrote `count` items at the start of the buffer, which is aligned for them
                    let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
                    return Ok(items.iter().map(value_of).collect());
                }
            }
        }
    }
}

/// The name and the value of an item that is still in the buffer with its name.
fn value_of(item: &PDH_RAW_COUNTER_ITEM_W) -> (String, Option<u64>) {
    let raw = &item.RawValue;
    let valid = matches!(raw.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA);
    // SAFETY: the name lies in the same buffer and ends in zero
    let name = unsafe { from_pointer(item.szName) };
    (name, valid.then_some(raw.FirstValue.cast_unsigned()))
}

impl Drop for PdhCounters {
    fn drop(&mut self) {
        // SAFETY: the query is open, and only this has it; its counters end with it
        unsafe { PdhCloseQuery(self.query) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_of_all_instances() {
        let names = ["% Processor Time", "no such counter", "Interrupts/sec"];
        let mut set = PdhCounters::open("Processor", &names).unwrap();
        let (first, second) = (set.read().unwrap(), set.read().unwrap());
        // one for each of the first group, and the sum
        assert!(first.len() >= 2 && first.keys().eq(second.keys()));
        for (name, row) in &second {
            assert_eq!((row.len(), row[1]), (3, None));
            assert!(row[0] >= first[name][0] && row[2] >= first[name][2]);
        }
        assert!(second["_Total"][2].is_some_and(|interrupts| interrupts > 0));

        let error = PdhCounters::open("no such object", &["x"]).unwrap_err();
        assert!(error.to_string().contains("no such object"));
        // the object is there with or without the role
        if let Ok(mut shares) = PdhCounters::open("SMB Server Shares", &["Received Bytes/sec"]) {
            shares.read().unwrap();
        }
    }
}
