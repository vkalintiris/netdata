// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the alert files, and does what people ask for on the configuration page.

use std::ffi::CStr;
use std::sync::{LazyLock, Mutex};

use netdata_agent::log::Priority;
use netdata_health_engine::configuration::{Author, Configuration, Defaults, Identified};
use netdata_health_engine::definition::{self, Definition, Item, Need, Program};
use netdata_health_engine::files::{self, Found};
use netdata_health_engine::pattern::Pattern;
use netdata_health_engine::rule::Repeat;

use crate::entry::{lock, log, set_rules, set_rules_of};
use crate::page::{
    self, ACCEPTED, ACCEPTED_BUT_OFF, Answer, Command, Form, Kind, NOT_IMPLEMENTED, OK, Origin,
    REFUSED, Request, Status, UNKNOWN, message,
};
use crate::{cloud, definitions, round, settings};
#[cfg(feature = "agent-tests")]
use crate::{player, trace};

#[derive(Default)]
struct State {
    configuration: Configuration,
    /// The names that `netdata.conf` allows.
    allowed: Pattern,
    /// The alerts of the dashboard, and what was changed there, can be missing.
    is_loading: bool,
}

/// Held while the rules in use are replaced, so that they are always those of the last change. Never held during a call of C
/// that can call back.
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

/// The alerts of `health.d` on the page.
pub(crate) struct HealthD;

impl Kind for HealthD {
    const ROOT: &'static CStr = c"health:alert:prototype";
    const PATH: &'static CStr = c"/health/alerts/prototypes";
    const HAS_TEST: bool = false;
    const ON: Status = Status::Accepted;

    fn configure(request: &Request<'_>) -> Answer {
        configure(request)
    }
}

/// As `netdata_health_load`.
pub(crate) fn load(user_directory: &[u8], stock_directory: &[u8]) {
    let repeat = Repeat {
        warning: settings::get().repeat_warning,
        critical: settings::get().repeat_critical,
    };
    let stock = Some(stock_directory).filter(|stock| !stock.is_empty());

    unlist_all();
    let mut configuration = Configuration::new(Defaults {
        program: settings::script().into(),
        recipient: settings::recipient().into(),
    });
    for found in files::find(user_directory, stock) {
        match found {
            Found::File { path, is_stock } => {
                let author = if is_stock {
                    Author::Stock
                } else {
                    Author::User
                };
                read_file(&path, author, repeat, &mut configuration);
            }
            Found::Problem(problem) => log(Priority::Error, &[&problem]),
        }
    }
    {
        let mut state = lock(&STATE);
        state.configuration = configuration;
        state.allowed = Pattern::new(settings::enabled_alerts());
    }
    list_all();

    let mut state = lock(&STATE);
    state.is_loading = false;
    set_rules(state.allowed.clone(), &state.configuration);
}

pub(crate) fn unload() {
    let mut state = lock(&STATE);
    *state = State::default();
    set_rules(Pattern::default(), &state.configuration);
}

fn unlist_all() {
    let names: Vec<Vec<u8>> = {
        let mut state = lock(&STATE);
        state.is_loading = true;
        let alerts = state.configuration.alerts();
        alerts.map(|(name, _)| name.to_vec()).collect()
    };
    for name in names.iter().map(|name| &name[..]).chain([&b""[..]]) {
        page::unlist::<HealthD>(name);
    }
}

fn list_all() {
    page::list_place::<HealthD>();
    // Those that people have made are listed by now. A file can have the name of one: that is not listed yet.
    let names: Vec<Vec<u8>> = {
        let state = lock(&STATE);
        let alerts = state.configuration.alerts();
        let of_files = alerts.filter(|(_, alert)| alert.is_in_files);
        of_files.map(|(name, _)| name.to_vec()).collect()
    };
    for name in names {
        list(&name);
    }
}

fn list(name: &[u8]) {
    let (place, author, is_on) = {
        let state = lock(&STATE);
        let Some(alert) = state.configuration.get(name) else {
            return;
        };
        let first = alert.first();
        (first.place.clone(), first.author, alert.is_on)
    };
    let origin = match author {
        Author::Stock => Origin::Stock,
        Author::User => Origin::User,
        Author::Dashboard => Origin::Page,
    };
    page::list::<HealthD>(name, &place, origin, is_on);
}

fn read_file(path: &[u8], author: Author, repeat: Repeat, configuration: &mut Configuration) {
    let problem = |text: &[u8]| {
        log(Priority::Error, &[text]);
        #[cfg(feature = "agent-tests")]
        trace::problem(text);
    };
    let Ok(text) = files::read(path) else {
        problem(&[b"Health configuration cannot read file '", path, b"'."].concat());
        return;
    };
    #[cfg(feature = "agent-tests")]
    trace::file(path, &text);
    for item in definition::read_file(&text, path, repeat) {
        match item {
            Item::Problem(text) => problem(&text),
            Item::Rule(rule) => {
                let line = rule.line.to_string();
                let place = [b"line=", line.as_bytes(), b",file=", path].concat();
                if check(&rule, 0, &place).is_ok() {
                    configuration.add(identify(*rule, author, place));
                }
            }
        }
    }
}

/// Refuses a rule that cannot be used, and says why in the log. `number` is its place in the alert.
fn check(rule: &Definition, number: usize, place: &[u8]) -> Result<(), &'static str> {
    rule.validate().inspect_err(|why| {
        let number = number.to_string();
        log(
            Priority::Error,
            &[
                b"HEALTH: alert '",
                &rule.rule.name,
                b"' rule ",
                number.as_bytes(),
                b" is invalid: ",
                why.as_bytes(),
                b". Source: ",
                place,
            ],
        );
        #[cfg(feature = "agent-tests")]
        trace::refused_rule(
            &Identified::new(rule.clone(), Author::User, place.to_vec()),
            why,
        );
    })
}

/// The identity of a valid rule. The database gets the rule as it was written, without what it leaves out: with the next event, or
/// from METASYNC.
fn identify(rule: Definition, author: Author, place: Vec<u8>) -> Identified {
    let rule = Identified::new(rule, author, place);
    #[cfg(feature = "agent-tests")]
    trace::rule(&rule);
    definitions::add(rule.clone());
    rule
}

fn configure(request: &Request<'_>) -> Answer {
    let Request {
        command,
        alert,
        added,
        payload,
        source: _,
        is_saved,
    } = *request;
    if alert.is_empty() {
        return match command {
            Command::Add => add(added, payload, is_saved),
            Command::ToFile => to_file(added, payload),
            Command::Schema => message(
                NOT_IMPLEMENTED,
                "schema not implemented yet for prototype templates",
            ),
            Command::Test => message(
                NOT_IMPLEMENTED,
                "test not implemented yet for prototype templates",
            ),
            _ => message(
                REFUSED,
                "action given is not supported for prototype templates",
            ),
        };
    }

    let (form, is_on, can_be_on) = match lock(&STATE).configuration.get(alert) {
        Some(found) => (found.json(), found.is_on, found.has_rule_that_is_on()),
        None => {
            return message(UNKNOWN, "no alert prototype is available by the name given");
        }
    };
    match command {
        Command::Get => in_form(Form::Json, form),
        Command::Schema => message(NOT_IMPLEMENTED, "schema not implemented yet"),
        Command::ToFile => to_file(alert, payload),
        Command::Update => {
            if let Err(refused) = replace(alert, payload, is_saved, "update") {
                return refused;
            }
            follow_page(alert);
            message(status_of(alert), "updated")
        }
        Command::Disable if !is_on => message(OK, "already disabled"),
        Command::Disable => {
            switch(alert, false);
            message(OK, "disabled")
        }
        Command::Enable if is_on => message(OK, "already enabled"),
        Command::Enable if !can_be_on => message(
            REFUSED,
            "all rules in this alert are disabled, so enabling the alert has no effect",
        ),
        Command::Enable => {
            switch(alert, true);
            message(ACCEPTED, "enabled")
        }
        Command::Remove => {
            change(alert, |configuration| configuration.remove(alert));
            page::unlist::<HealthD>(alert);
            message(OK, "deleted")
        }
        Command::Test | Command::Add | Command::Restart => message(
            REFUSED,
            "action given is not supported for the prototype job",
        ),
    }
}

fn add(name: &[u8], payload: &[u8], is_saved: bool) -> Answer {
    if let Err(refused) = replace(name, payload, is_saved, "add") {
        return refused;
    }
    // this can switch it off
    list(name);
    follow_page(name);
    message(status_of(name), "accepted")
}

fn status_of(name: &[u8]) -> u16 {
    let state = lock(&STATE);
    let is_on = state
        .configuration
        .get(name)
        .is_some_and(|alert| alert.is_on);
    if is_on { ACCEPTED } else { ACCEPTED_BUT_OFF }
}

fn switch(name: &[u8], is_on: bool) {
    change(name, |configuration| {
        if let Some(alert) = configuration.get_mut(name) {
            alert.is_on = is_on;
        }
    });
    page::show::<HealthD>(name, is_on);
}

fn follow_page(name: &[u8]) {
    page::follow::<HealthD>(name, |is_off| {
        let state = lock(&STATE);
        let Some(alert) = state.configuration.get(name) else {
            return true;
        };
        let is_on = !is_off && alert.has_rule_that_is_on();
        if alert.is_on == is_on {
            return true;
        }
        drop(state);
        switch(name, is_on);
        false
    });
}

/// Changes the alert with this name, and then renews its alerts on all hosts.
fn change(name: &[u8], change: impl FnOnce(&mut Configuration)) {
    {
        let mut state = lock(&STATE);
        change(&mut state.configuration);
        set_rules_of(name, state.configuration.get(name));
    }
    // Without the lock, so another change can come in between. The alerts get the rules of the last one all the same.
    round::renew(name);
}

/// Takes the rules of a payload into use. An alert that a person has switched off stays off.
fn replace(name: &[u8], payload: &[u8], is_saved: bool, action: &str) -> Result<(), Answer> {
    let definitions = read_payload(name, payload, Need::Required, is_saved).map_err(|error| {
        // A saved change has no caller who reads the answer. The reason stays out of the log: the texts of an alert can be
        // confidential.
        log(
            Priority::Error,
            &[
                b"HEALTH DYNCFG: rejected '",
                action.as_bytes(),
                b"' of alert prototype '",
                name,
                b"'",
            ],
        );
        message(REFUSED, error)
    })?;
    for (number, rule) in definitions.iter().enumerate() {
        check(rule, number, b"").map_err(|why| message(REFUSED, why))?;
    }

    let mut rules = Vec::with_capacity(definitions.len());
    for rule in definitions {
        let rule = identify(rule, Author::Dashboard, Vec::new());
        // at a start Cloud asks for those that it does not know
        if !lock(&STATE).is_loading {
            cloud::tell_of(&rule.hash);
        }
        rules.push(rule);
    }
    let is_off = page::is_switched_off::<HealthD>(name);
    #[cfg(feature = "agent-tests")]
    player::before_change(name);
    change(name, |configuration| {
        configuration.replace(name, rules, is_off);
    });
    Ok(())
}

fn read_payload(
    name: &[u8],
    payload: &[u8],
    need: Need,
    is_saved: bool,
) -> Result<Vec<Definition>, Vec<u8>> {
    let own = lock(&STATE).configuration.defaults().program.clone();
    let program = Program {
        own: &own,
        is_saved,
    };
    let read = definition::read_payload(payload, name, need, program);
    for warning in &read.warnings {
        log(Priority::Warning, &[warning]);
    }
    read.definitions
}

fn in_form(form: Form, text: Vec<u8>) -> Answer {
    let status = OK;
    Answer { status, form, text }
}

fn to_file(name: &[u8], payload: &[u8]) -> Answer {
    match read_payload(name, payload, Need::Optional, false) {
        Ok(definitions) => in_form(Form::Text, definition::write_file(&definitions)),
        Err(error) => message(REFUSED, error),
    }
}

/// Whether an alert of `health.d` that is on has this name. Both kinds would be one alert on the dashboard and in Cloud. `None`
/// while the files are read again.
pub fn is_taken(name: &[u8]) -> Option<bool> {
    let state = lock(&STATE);
    let alert = state.configuration.get(name);
    let is_taken = state.allowed.accepts(name) && alert.is_some_and(|alert| alert.is_on);
    (!state.is_loading).then_some(is_taken)
}

/// Calls `visit` with the first rule of each alert.
pub(crate) fn each(mut visit: impl FnMut(&Definition)) {
    for (_, alert) in lock(&STATE).configuration.alerts() {
        visit(&alert.first().definition);
    }
}

#[cfg(feature = "agent-tests")]
pub(crate) fn each_rule(mut visit: impl FnMut(&Identified)) {
    for (_, alert) in lock(&STATE).configuration.alerts() {
        for rule in alert.rules() {
            visit(rule);
        }
    }
}
