// SPDX-License-Identifier: GPL-3.0-or-later
//! IOReport: counters of the parts of the processor, such as the energy and the states of its graphics, which any user may
//! read. The library has no documentation.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::Duration;
use std::{io, ptr};

use objc2_core_foundation::{
    CFArray, CFDictionary, CFMutableDictionary, CFRetained, CFString, CFType,
};

use super::private::{Given, Lent, Library, owned, owned_as};

/// More states than a channel can have.
const STATES_MAX: i32 = 1024;
/// The member of a sample that has the list of its channels.
const CHANNELS: &str = "IOReportChannels";

struct Api {
    copy_all_channels: unsafe extern "C" fn(u64, u64) -> Given,
    create_subscription: unsafe extern "C" fn(
        *const c_void,
        &CFMutableDictionary,
        *mut Given,
        u64,
        *const c_void,
    ) -> Given,
    create_samples: unsafe extern "C" fn(&CFType, &CFMutableDictionary, *const c_void) -> Given,
    create_samples_delta: unsafe extern "C" fn(&CFType, &CFType, *const c_void) -> Given,
    group: unsafe extern "C" fn(&CFDictionary) -> Lent,
    subgroup: unsafe extern "C" fn(&CFDictionary) -> Lent,
    name: unsafe extern "C" fn(&CFDictionary) -> Lent,
    unit: unsafe extern "C" fn(&CFDictionary) -> Lent,
    number: unsafe extern "C" fn(&CFDictionary, i32) -> i64,
    state_count: unsafe extern "C" fn(&CFDictionary) -> i32,
    state_name: unsafe extern "C" fn(&CFDictionary, i32) -> Lent,
    state_residency: unsafe extern "C" fn(&CFDictionary, i32) -> i64,
}

impl Api {
    fn load() -> io::Result<Self> {
        let library = Library::open(c"/usr/lib/libIOReport.dylib")?;
        // SAFETY: these are their types, as other programs found them
        unsafe {
            Ok(Self {
                copy_all_channels: library.function(c"IOReportCopyAllChannels")?,
                create_subscription: library.function(c"IOReportCreateSubscription")?,
                create_samples: library.function(c"IOReportCreateSamples")?,
                create_samples_delta: library.function(c"IOReportCreateSamplesDelta")?,
                group: library.function(c"IOReportChannelGetGroup")?,
                subgroup: library.function(c"IOReportChannelGetSubGroup")?,
                name: library.function(c"IOReportChannelGetChannelName")?,
                unit: library.function(c"IOReportChannelGetUnitLabel")?,
                number: library.function(c"IOReportSimpleGetIntegerValue")?,
                state_count: library.function(c"IOReportStateGetCount")?,
                state_name: library.function(c"IOReportStateGetNameForIndex")?,
                state_residency: library.function(c"IOReportStateGetResidency")?,
            })
        }
    }

    fn get() -> io::Result<&'static Self> {
        static API: OnceLock<Result<Api, String>> = OnceLock::new();
        let api = API.get_or_init(|| Self::load().map_err(|error| error.to_string()));
        api.as_ref()
            .map_err(|error| io::Error::other(error.as_str()))
    }

    /// Which of the wanted channels this is.
    fn which(&self, channel: &CFDictionary, wanted: &[Wanted]) -> Option<Wanted> {
        // SAFETY: the argument is a channel, and what it lends lives as long as the channel
        let (group, name) = unsafe { (text((self.group)(channel))?, text((self.name)(channel))?) };
        let mut same = wanted
            .iter()
            .filter(|one| one.group == group && one.name == name);
        let first = same.next()?;
        // SAFETY: as above
        let subgroup = || unsafe { text((self.subgroup)(channel)) }.unwrap_or_default();
        std::iter::once(first)
            .chain(same)
            .find(|one| one.subgroup.is_none_or(|wanted| wanted == subgroup()))
            .copied()
    }

    fn read(&self, channel: &CFDictionary, which: Wanted) -> Channel {
        // SAFETY: the argument is a channel, what it lends is copied, and a channel of another kind gives numbers that make
        // no sense, but no fault
        unsafe {
            let states = |index| {
                let name = text((self.state_name)(channel, index)).unwrap_or_default();
                (name, (self.state_residency)(channel, index))
            };
            Channel {
                name: which.name,
                unit: text((self.unit)(channel)).unwrap_or_default(),
                data: match which.kind {
                    Kind::Number => Data::Number((self.number)(channel, 0)),
                    Kind::States => {
                        let count = (self.state_count)(channel).clamp(0, STATES_MAX);
                        Data::States((0..count).map(states).collect())
                    }
                },
            }
        }
    }
}

/// A text without the spaces that some have around them.
///
/// # Safety
///
/// It is null or an object that lives during the call.
unsafe fn text(lent: Lent) -> Option<String> {
    // SAFETY: the caller says so
    let text = unsafe { lent.as_ref() }?.downcast_ref::<CFString>()?;
    Some(text.to_string().trim().to_owned())
}

fn channels_of(sample: &CFType) -> Option<Vec<CFRetained<CFDictionary>>> {
    let sample = sample.downcast_ref::<CFDictionary>()?;
    // SAFETY: what it has in it are objects, whose type is checked when they are used
    let sample = unsafe { sample.cast_unchecked::<CFString, CFType>() };
    let list = sample.get(&CFString::from_static_str(CHANNELS))?;
    let list = list.downcast::<CFArray>().ok()?;
    // SAFETY: as above
    let list = unsafe { list.cast_unchecked::<CFType>() };
    Some(list.iter().filter_map(|one| one.downcast().ok()).collect())
}

/// What a channel counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Number,
    /// The time in each of its states.
    States,
}

/// A channel to read.
#[derive(Clone, Copy, Debug)]
pub struct Wanted {
    pub group: &'static str,
    /// `None`: it does not matter.
    pub subgroup: Option<&'static str>,
    pub name: &'static str,
    pub kind: Kind,
}

/// How much a channel counted between two samples.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub name: &'static str,
    pub unit: String,
    pub data: Data,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    Number(i64),
    /// Names and times.
    States(Vec<(String, i64)>),
}

/// Some channels, and their last sample.
pub struct Subscription {
    api: &'static Api,
    wanted: &'static [Wanted],
    subscription: CFRetained<CFType>,
    channels: CFRetained<CFMutableDictionary>,
    last: Option<(Duration, CFRetained<CFType>)>,
}

/// Whether this macOS has IOReport with all the functions that are needed.
pub fn check() -> io::Result<()> {
    Api::get().map(|_| ())
}

impl Subscription {
    /// It looks at all channels there are, thousands, which takes 50 ms.
    pub fn open(wanted: &'static [Wanted]) -> io::Result<Self> {
        let api = Api::get()?;
        let none = |what| move || io::Error::other(format!("IOReport gives no {what}"));
        // SAFETY: there are no options, and the list is ours
        let all = unsafe { owned((api.copy_all_channels)(0, 0)) }.ok_or_else(none("channels"))?;
        let mut channels = channels_of(&all).ok_or_else(none("list of channels"))?;
        channels.retain(|channel| api.which(channel, wanted).is_some());
        if channels.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "IOReport has none of the channels",
            ));
        }
        let all = all
            .downcast_ref::<CFDictionary>()
            .ok_or_else(none("channels"))?;
        // SAFETY: zero is no limit, and the copy has the types of the original
        let copy = unsafe { CFMutableDictionary::new_copy(None, 0, Some(all)) };
        let copy = copy.ok_or(io::ErrorKind::OutOfMemory)?;
        let list = CFArray::from_retained_objects(&channels);
        // SAFETY: its keys are texts and its values objects
        unsafe { copy.cast_unchecked::<CFString, CFType>() }
            .set(&CFString::from_static_str(CHANNELS), list.as_opaque());
        let mut subscribed = None;
        // SAFETY: the description is one that IOReport made, with fewer channels; both results are ours
        let (subscription, _subscribed) = unsafe {
            let given =
                (api.create_subscription)(ptr::null(), &copy, &raw mut subscribed, 0, ptr::null());
            (owned(given), owned(subscribed))
        };
        Ok(Self {
            api,
            wanted,
            subscription: subscription.ok_or_else(none("subscription"))?,
            channels: copy,
            last: None,
        })
    }

    /// What the channels counted since the last call, and how long that is, with the time that the machine slept. `None` the
    /// first time.
    pub fn since_last(&mut self) -> io::Result<Option<(Duration, Vec<Channel>)>> {
        let none = || io::Error::other("IOReport gives no sample");
        // SAFETY: both were made for each other, and the sample is ours
        let sample = unsafe {
            owned_as::<CFDictionary>((self.api.create_samples)(
                &self.subscription,
                &self.channels,
                ptr::null(),
            ))
        };
        let sample: CFRetained<CFType> = sample.ok_or_else(none)?.into();
        let now = super::since_boot();
        let Some((then, old)) = self.last.replace((now, sample.clone())) else {
            return Ok(None);
        };
        // SAFETY: both are samples of this subscription, and the difference is ours
        let counted = unsafe { owned((self.api.create_samples_delta)(&old, &sample, ptr::null())) };
        let channels = counted.as_deref().and_then(channels_of).ok_or_else(none)?;
        let read = |channel: &CFRetained<CFDictionary>| {
            let which = self.api.which(channel, self.wanted)?;
            Some(self.api.read(channel, which))
        };
        let channels = channels.iter().filter_map(read).collect();
        Ok(Some((now.saturating_sub(then), channels)))
    }
}
