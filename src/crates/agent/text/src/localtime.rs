// SPDX-License-Identifier: GPL-3.0-or-later
//! Broken-down time. UTC is computed here; local time comes from libc, so that `TZ` and the zone database are
//! read exactly as the C daemon reads them.

#[derive(Clone, Copy)]
pub(crate) struct Tm {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// Sunday is zero.
    pub weekday: u32,
    /// Seconds east of UTC.
    pub offset: i64,
}

/// Days since the epoch of a date of the proleptic Gregorian calendar. Days past the end of a month roll over.
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `None` where `gmtime_r()` fails: the year does not fit in an `int`.
pub(crate) fn utc(t: i64) -> Option<Tm> {
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400) as u32;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);

    i32::try_from(year - 1900).ok()?;

    Some(Tm {
        year,
        month,
        day,
        hour: secs / 3600,
        minute: secs / 60 % 60,
        second: secs % 60,
        weekday: (days + 4).rem_euclid(7) as u32,
        offset: 0,
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn local(t: i64) -> Option<Tm> {
    let t: libc::time_t = t;
    // SAFETY: `libc::tm` is plain data (integers and a pointer), for which all zeroes is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the duration of the call, and `localtime_r` keeps neither.
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return None;
    }

    Some(Tm {
        year: i64::from(tm.tm_year) + 1900,
        month: tm.tm_mon as u32 + 1,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
        second: tm.tm_sec as u32,
        weekday: tm.tm_wday as u32,
        offset: tm.tm_gmtoff,
    })
}
