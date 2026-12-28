// SPDX-License-Identifier: GPL-3.0-or-later
//! What `netdata.conf` says about alerts. It is read once, before the first host is made.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::interface::{Bytes, Settings};

const DAY: u32 = 86400;

/// Until the file is read.
const DEFAULTS: Settings = Settings {
    is_stock_used: true,
    enabled_alerts: text(c""),
    script: text(c""),
    recipient: text(c""),
    user_directory: text(c""),
    repeat_warning: 0,
    repeat_critical: 0,
    is_summary_used: true,
    script_time_limit: 120,
    round_every: 10,
    pause_after_sleep: 60,
    log_retention: 5 * DAY,
    log_entries: 1000,
};

/// Of a host for which they do not count yet.
static NONE: Settings = Settings {
    log_entries: 0,
    ..DEFAULTS
};

static READ: OnceLock<Settings> = OnceLock::new();

static IS_ON: AtomicBool = AtomicBool::new(true);

// SAFETY: nobody changes the texts of the settings here, or frees them. Other values stay on the thread that has them.
unsafe impl Send for Settings {}
// SAFETY: as above.
unsafe impl Sync for Settings {}

const fn text(text: &'static std::ffi::CStr) -> Bytes {
    Bytes::of(text.to_bytes())
}

/// # Safety
/// The texts are valid.
pub(crate) unsafe fn set(read: &Settings) {
    READ.get_or_init(|| {
        let kept = |text: Bytes| {
            // SAFETY: the caller promises it.
            let kept = [unsafe { text.get() }, b"\0"].concat().leak();
            Bytes::of(&kept[..text.len])
        };
        Settings {
            enabled_alerts: kept(read.enabled_alerts),
            script: kept(read.script),
            recipient: kept(read.recipient),
            user_directory: kept(read.user_directory),
            ..*read
        }
    });
}

pub fn get() -> &'static Settings {
    static UNREAD: Settings = DEFAULTS;
    READ.get().unwrap_or(&UNREAD)
}

/// For a host.
pub(crate) fn of(counts: bool) -> &'static Settings {
    if counts { get() } else { &NONE }
}

/// For the alerts of a host that name none.
pub(crate) fn script_of(counts: bool) -> &'static [u8] {
    // SAFETY: nobody changes or frees the texts of `of`.
    unsafe { of(counts).script.get() }
}

fn text_in(field: fn(&Settings) -> Bytes) -> &'static [u8] {
    // SAFETY: nobody changes or frees the texts of `get`.
    unsafe { field(get()).get() }
}

pub(crate) fn enabled_alerts() -> &'static [u8] {
    text_in(|settings| settings.enabled_alerts)
}

pub(crate) fn script() -> &'static [u8] {
    text_in(|settings| settings.script)
}

pub fn recipient() -> &'static [u8] {
    text_in(|settings| settings.recipient)
}

pub(crate) fn user_directory() -> &'static [u8] {
    text_in(|settings| settings.user_directory)
}

pub(crate) fn is_on() -> bool {
    IS_ON.load(Ordering::Relaxed)
}

pub(crate) fn switch(is_on: bool) {
    IS_ON.store(is_on, Ordering::Relaxed);
}
