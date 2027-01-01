// SPDX-License-Identifier: GPL-3.0-or-later
//! Broken-down time. UTC is computed here; local time comes from `chrono`, which reads `TZ` and the zone database as
//! libc does, and on Windows takes the zone of the computer.

use chrono::{DateTime, Datelike, Local, Timelike};

#[derive(Clone, Copy)]
pub(crate) struct Tm {
    pub(crate) year: i64,
    pub(crate) month: u32,
    pub(crate) day: u32,
    pub(crate) hour: u32,
    pub(crate) minute: u32,
    pub(crate) second: u32,
    /// Sunday is zero.
    pub(crate) weekday: u32,
    /// Seconds east of UTC.
    pub(crate) offset: i64,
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

/// Local time. Unix: in the zone of `TZ`, or of `/etc/localtime` when it is not set; UTC when neither can be read.
/// `None` for a time beyond the years of the calendar.
pub(crate) fn local(t: i64) -> Option<Tm> {
    let time = DateTime::from_timestamp(t, 0)?.with_timezone(&Local);

    Some(Tm {
        year: i64::from(time.year()),
        month: time.month(),
        day: time.day(),
        hour: time.hour(),
        minute: time.minute(),
        second: time.second(),
        weekday: time.weekday().num_days_from_sunday(),
        offset: i64::from(time.offset().local_minus_utc()),
    })
}
