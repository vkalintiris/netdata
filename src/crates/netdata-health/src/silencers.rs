// SPDX-License-Identifier: GPL-3.0-or-later
//! What users silenced, for the alerts of all hosts, and the file that keeps it over a restart.

use std::sync::{Arc, LazyLock, Mutex};

use netdata_health_engine::files;
use netdata_health_engine::silencers::{Answer, Silencers};

use crate::entry::{lock, log};
use crate::interface::Severity;

/// A longer file is not read: it is none that Netdata wrote.
const LONGEST_FILE: usize = 64 << 20;

#[derive(Default)]
struct State {
    /// The engine of a host uses them for a whole pass.
    silencers: Arc<Silencers>,
    file: Vec<u8>,
}

/// Held from a change until it is saved, so that the file always has the last one.
static SAVING: Mutex<()> = Mutex::new(());

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

pub(crate) fn in_use() -> Arc<Silencers> {
    lock(&STATE).silencers.clone()
}

/// Nothing is silenced until the file is loaded.
pub(crate) fn set_file(file: &[u8]) {
    lock(&STATE).file = file.into();
}

pub(crate) fn load() {
    let file = lock(&STATE).file.clone();
    if !files::exists(&file) {
        let text = [
            b"Cannot open the file ",
            &file[..],
            b", so Netdata will work with the default health configuration.",
        ];
        log(Severity::Info, &text);
        return;
    }
    let Ok(Some(text)) = files::read_short(&file, LONGEST_FILE) else {
        let most = LONGEST_FILE.to_string();
        let text = [
            b"Cannot read health silencers file ",
            &file[..],
            b", or it is larger than ",
            most.as_bytes(),
            b" bytes.",
        ];
        log(Severity::Error, &text);
        return;
    };
    let Some(silencers) = Silencers::from_json(&text) else {
        let text = [b"Cannot parse health silencers file ", &file[..]];
        log(Severity::Error, &text);
        return;
    };
    lock(&STATE).silencers = Arc::new(silencers);
    log(Severity::Info, &[b"Parsed health silencers file ", &file]);
}

/// Does what a query of the API asks for, and saves it.
pub(crate) fn run(query: &[u8]) -> Answer {
    let _saving = lock(&SAVING);
    let (answer, file, text) = {
        let mut state = lock(&STATE);
        let answer = Arc::make_mut(&mut state.silencers).run(query);
        (answer, state.file.clone(), state.silencers.to_json())
    };
    if answer.is_change {
        save(&file, &text);
    }
    answer
}

fn save(file: &[u8], text: &[u8]) {
    let Err(error) = files::write(file, text) else {
        log(Severity::Info, &[b"Silencer changes written to ", file]);
        return;
    };
    let error = files::reason(&error);
    let text = [
        b"Silencer changes could not be written to ",
        file,
        b". Error ",
        error.as_bytes(),
    ];
    log(Severity::Error, &text);
}
