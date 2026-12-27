// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the alert files, and does what people ask for on the configuration page.

use std::sync::{LazyLock, Mutex};

use netdata_health_engine::configuration::{Author, Configuration, Defaults, Identified};
use netdata_health_engine::definition::{self, Definition, Item, Need, Program};
use netdata_health_engine::expression::Expression;
use netdata_health_engine::files::{self, Found};
use netdata_health_engine::pattern::Pattern;
use netdata_health_engine::rule::Repeat;

use crate::entry::{lock, set_rules, set_rules_of};
use crate::interface::{self as c, Bytes, Command};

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

/// The status and the text of an answer.
type Answer = (u16, Vec<u8>);

/// As HTTP statuses. The dynamic configuration has some of its own.
const OK: u16 = 200;
const ACCEPTED: u16 = 202;
const ACCEPTED_BUT_OFF: u16 = 298;
const REFUSED: u16 = 400;
const UNKNOWN: u16 = 404;
const NOT_IMPLEMENTED: u16 = 501;

fn message(status: u16, text: &str) -> Answer {
    (status, text.into())
}

fn log(severity: c::Severity, parts: &[&[u8]]) {
    let text = parts.concat();
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_health_log(severity, Bytes::of(&text)) }
}

/// # Safety
/// As `netdata_health_load`.
pub(crate) unsafe fn load(settings: &c::Settings) {
    // SAFETY: the caller promises that the texts are valid.
    let text = |text: Bytes| unsafe { text.get() };
    let repeat = Repeat {
        warning: settings.repeat_warning,
        critical: settings.repeat_critical,
    };
    let stock = Some(text(settings.stock_directory)).filter(|stock| !stock.is_empty());

    unlist_all();
    let mut configuration = Configuration::new(Defaults {
        program: text(settings.program).into(),
        recipient: text(settings.recipient).into(),
    });
    for found in files::find(text(settings.user_directory), stock) {
        match found {
            Found::File { path, is_stock } => {
                let author = if is_stock {
                    Author::Stock
                } else {
                    Author::User
                };
                read_file(&path, author, repeat, &mut configuration);
            }
            Found::Problem(problem) => log(c::Severity::Error, &[&problem]),
        }
    }
    {
        let mut state = lock(&STATE);
        state.configuration = configuration;
        state.allowed = Pattern::new(text(settings.enabled_alerts));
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
        // SAFETY: the name is valid for the call.
        unsafe { c::nd_health_unlist(Bytes::of(name)) }
    }
}

fn list_all() {
    // SAFETY: nothing is asked of the caller.
    unsafe { c::nd_health_list_place() };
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
    let author = match author {
        Author::Stock => c::Author::Stock,
        Author::User => c::Author::User,
        Author::Dashboard => c::Author::Dashboard,
    };
    // SAFETY: the texts are valid for the call.
    unsafe { c::nd_health_list(Bytes::of(name), Bytes::of(&place), author, is_on) }
}

fn read_file(path: &[u8], author: Author, repeat: Repeat, configuration: &mut Configuration) {
    let problem = |text: &[u8]| {
        log(c::Severity::Error, &[text]);
        #[cfg(feature = "agent-tests")]
        // SAFETY: the text is valid for the call.
        unsafe {
            c::nd_health_trace_problem(Bytes::of(text));
        }
    };
    let Ok(text) = files::read(path) else {
        problem(&[b"Health configuration cannot read file '", path, b"'."].concat());
        return;
    };
    #[cfg(feature = "agent-tests")]
    // SAFETY: the path is valid for the call.
    unsafe {
        c::nd_health_trace_file(Bytes::of(path));
    }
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
            c::Severity::Error,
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
        trace(
            &Identified::new(rule.clone(), Author::User, place.to_vec()),
            why,
        );
    })
}

/// The identity of a valid rule. The database gets the rule as it was written, without what it leaves out.
fn identify(rule: Definition, author: Author, place: Vec<u8>) -> Identified {
    let rule = Identified::new(rule, author, place);
    #[cfg(feature = "agent-tests")]
    trace(&rule, "");
    // SAFETY: the texts are valid for the call.
    c::Definition::with(&rule, |definition| unsafe {
        c::nd_health_store(definition)
    });
    rule
}

#[cfg(feature = "agent-tests")]
fn trace(rule: &Identified, why: &str) {
    let hashed = rule.definition.json();
    c::Definition::with(rule, |definition| {
        let (hashed, why) = (Bytes::of(&hashed), Bytes::of(why.as_bytes()));
        // SAFETY: the texts are valid for the call.
        unsafe { c::nd_health_trace_definition(definition, rule.definition.line, hashed, why) }
    });
}

pub(crate) fn configure(
    command: Command,
    alert: &[u8],
    added: &[u8],
    payload: &[u8],
    is_saved: bool,
) -> Answer {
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

    let (page, is_on, can_be_on) = match lock(&STATE).configuration.get(alert) {
        Some(found) => (found.json(), found.is_on, found.has_rule_that_is_on()),
        None => {
            return message(UNKNOWN, "no alert prototype is available by the name given");
        }
    };
    match command {
        Command::Get => (OK, page),
        Command::Schema => message(NOT_IMPLEMENTED, "schema not implemented yet"),
        Command::ToFile => to_file(alert, payload),
        Command::Update => match replace(alert, payload, is_saved, "update") {
            Ok(status) => message(status, "updated"),
            Err(refused) => refused,
        },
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
            // SAFETY: the name is valid for the call.
            unsafe { c::nd_health_unlist(Bytes::of(alert)) };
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
    // SAFETY: the name is valid for the call.
    unsafe { c::nd_health_show(Bytes::of(name), is_on) };
}

/// Changes the alert with this name, and then renews its alerts on all hosts.
fn change(name: &[u8], change: impl FnOnce(&mut Configuration)) {
    {
        let mut state = lock(&STATE);
        change(&mut state.configuration);
        set_rules_of(name, state.configuration.get(name));
    }
    // Without the lock, so another change can come in between. The alerts get the rules of the last one all the same.
    // SAFETY: the name is valid for the call.
    unsafe { c::nd_health_renew(Bytes::of(name)) };
}

/// Takes the rules of a payload into use. Returns the status of the answer.
fn replace(name: &[u8], payload: &[u8], is_saved: bool, action: &str) -> Result<u16, Answer> {
    let definitions = read_payload(name, payload, Need::Required, is_saved).map_err(|error| {
        // A saved change has no caller who reads the answer. The reason stays out of the log: the texts of an alert can be
        // confidential.
        log(
            c::Severity::Error,
            &[
                b"HEALTH DYNCFG: rejected '",
                action.as_bytes(),
                b"' of alert prototype '",
                name,
                b"'",
            ],
        );
        (REFUSED, error)
    })?;
    for (number, rule) in definitions.iter().enumerate() {
        check(rule, number, b"").map_err(|why| message(REFUSED, why))?;
    }

    let mut rules = Vec::with_capacity(definitions.len());
    for rule in definitions {
        let rule = identify(rule, Author::Dashboard, Vec::new());
        // at a start Cloud asks for those that it does not know
        if !lock(&STATE).is_loading {
            // SAFETY: the hash is valid for the call.
            unsafe { c::nd_health_tell_cloud(&rule.hash) };
        }
        rules.push(rule);
    }
    change(name, |configuration| configuration.replace(name, rules));
    Ok(status_of(name))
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
        log(c::Severity::Warning, &[warning]);
    }
    read.definitions
}

fn to_file(name: &[u8], payload: &[u8]) -> Answer {
    match read_payload(name, payload, Need::Optional, false) {
        Ok(definitions) => (OK, definition::write_file(&definitions)),
        Err(error) => (REFUSED, error),
    }
}

pub(crate) fn is_taken(name: &[u8]) -> c::Taken {
    let state = lock(&STATE);
    if state.is_loading {
        return c::Taken::Unknown;
    }
    let alert = state.configuration.get(name);
    if state.allowed.accepts(name) && alert.is_some_and(|alert| alert.is_on) {
        c::Taken::Yes
    } else {
        c::Taken::No
    }
}

/// Calls `visit` with the first rule of each alert.
pub(crate) fn each(mut visit: impl FnMut(&Definition)) {
    for (_, alert) in lock(&STATE).configuration.alerts() {
        visit(&alert.first().definition);
    }
}

#[cfg(feature = "agent-tests")]
pub(crate) fn each_rule(mut visit: impl FnMut(&c::Definition)) {
    for (_, alert) in lock(&STATE).configuration.alerts() {
        for rule in alert.rules() {
            c::Definition::with(rule, &mut visit);
        }
    }
}

impl c::Definition {
    pub(crate) fn with<T>(from: &Identified, call: impl FnOnce(&Self) -> T) -> T {
        let Definition {
            rule,
            line: _,
            kind,
            component,
            class,
            units,
            lookup,
            exec,
            recipient,
            custom_repeat,
        } = &from.definition;
        let sources = [&rule.calculation, &rule.warning, &rule.critical]
            .map(|expression| expression.as_ref().map_or(&b""[..], Expression::source));
        let printed = sources.map(|source| {
            let parsed = Expression::parse_and_print(source);
            parsed.map(|(_, printed)| printed).unwrap_or_default()
        });
        let formula = |index: usize| c::Formula {
            source: Bytes::of(sources[index]),
            printed: Bytes::of(&printed[index]),
        };
        call(&Self {
            hash: from.hash,
            name: Bytes::of(&rule.name),
            is_template: rule.template,
            on: Bytes::of(&rule.on),
            host_labels: Bytes::of(&rule.host_labels),
            chart_labels: Bytes::of(&rule.chart_labels),
            exec: Bytes::of(exec),
            recipient: Bytes::of(recipient),
            class: Bytes::of(class),
            component: Bytes::of(component),
            r#type: Bytes::of(kind),
            source: Bytes::of(&from.place),
            units: Bytes::of(units),
            summary: Bytes::of(&rule.summary),
            info: Bytes::of(&rule.info),
            every: rule.every,
            after: rule.after,
            before: rule.before,
            dimensions: Bytes::of(&lookup.dimensions),
            time_group: Bytes::of(lookup.group.name().as_bytes()),
            comparison: Bytes::of(lookup.comparison.name().as_bytes()),
            dimension_group: Bytes::of(lookup.dimension_group.name().as_bytes()),
            data_source: Bytes::of(lookup.source.name().as_bytes()),
            operand: lookup.operand,
            condition: Bytes::of(&lookup.condition),
            options: lookup.options.0,
            calculation: formula(0),
            warning: formula(1),
            critical: formula(2),
            no_clear_notification: rule.no_clear_notification,
            delay_up: rule.delay.up,
            delay_down: rule.delay.down,
            delay_max: rule.delay.max,
            delay_multiplier: rule.delay.multiplier,
            has_own_repeat: *custom_repeat,
            repeat_warning: rule.repeat.warning,
            repeat_critical: rule.repeat.critical,
        })
    }
}
