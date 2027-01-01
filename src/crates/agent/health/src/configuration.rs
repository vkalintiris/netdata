// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the alert files, and does what people ask for on the configuration page.

use netdata_health_engine::configuration::{Author, Configuration, Defaults, Identified};
use netdata_health_engine::definition::{self, Definition, Item, Need, Program};
use netdata_health_engine::files::{self, Found};
use netdata_health_engine::pattern::Pattern;

use crate::Health;
use crate::page::{
    self, ACCEPTED, ACCEPTED_BUT_OFF, Answer, Command, Form, NOT_IMPLEMENTED, OK, Origin, REFUSED,
    ROOT, Request, UNKNOWN, id_of, message,
};
use crate::rules::RuleSet;
use nd_base::lock;

#[derive(Default)]
pub(crate) struct State {
    configuration: Configuration,
    /// The names that `netdata.conf` allows.
    allowed: Pattern,
    /// The alerts of the dashboard, and what was changed there, can be missing.
    is_loading: bool,
}

fn shown(text: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(text)
}

/// Refuses a rule that cannot be used, and says why in the log. `number` is its place in the alert.
fn check(rule: &Definition, number: usize, place: &[u8]) -> Result<(), &'static str> {
    rule.validate().inspect_err(|why| {
        tracing::error!(
            "HEALTH: alert '{}' rule {number} is invalid: {why}. Source: {}",
            shown(&rule.rule.name),
            shown(place)
        );
    })
}

impl Health {
    /// Reads the alert files for the first time. The changes of people come from the page before this returns.
    pub fn load(&self) {
        self.load_silencers();
        self.load_files();
    }

    /// Reads the alert files again, and makes all alerts anew. What is silenced stays as it is.
    pub fn reload(&self) {
        self.load_files();
        self.make_all_anew();
    }

    /// The state is locked while the rules in use are replaced, so that they are always those of the last change. It is never
    /// locked during a call of the page, which can call back.
    fn load_files(&self) {
        if !self.settings.is_on {
            return;
        }
        self.unlist_all();
        let mut configuration = Configuration::new(Defaults {
            program: self.settings.script.clone(),
            recipient: self.settings.recipient.clone(),
        });
        let stock = self.settings.stock_files.as_deref();
        for found in files::find(
            &self.settings.user_files,
            stock.filter(|stock| !stock.is_empty()),
        ) {
            match found {
                Found::File { path, is_stock } => {
                    let author = if is_stock {
                        Author::Stock
                    } else {
                        Author::User
                    };
                    self.read_file(&path, author, &mut configuration);
                }
                Found::Problem(problem) => tracing::error!("{}", shown(&problem)),
            }
        }
        {
            let mut state = lock(&self.configuration);
            state.configuration = configuration;
            state.allowed = Pattern::new(&self.settings.enabled_alerts);
        }
        self.list_all();

        let mut state = lock(&self.configuration);
        state.is_loading = false;
        let set = RuleSet::of(state.allowed.clone(), &state.configuration);
        self.put_in_use(set);
    }

    fn unlist_all(&self) {
        let names: Vec<Vec<u8>> = {
            let mut state = lock(&self.configuration);
            state.is_loading = true;
            let alerts = state.configuration.alerts();
            alerts.map(|(name, _)| name.to_vec()).collect()
        };
        for name in names {
            self.page.unlist(&id_of(&name));
        }
        self.page.unlist(ROOT);
    }

    fn list_all(&self) {
        self.page.list(&page::Item {
            id: ROOT,
            source: "internal",
            origin: Origin::Internal,
            is_on: true,
            is_place: true,
        });
        // Those that people have made are listed by now. A file can have the name of one: that is not listed yet.
        let names: Vec<Vec<u8>> = {
            let state = lock(&self.configuration);
            let alerts = state.configuration.alerts();
            let of_files = alerts.filter(|(_, alert)| alert.is_in_files);
            of_files.map(|(name, _)| name.to_vec()).collect()
        };
        for name in names {
            self.list_alert(&name);
        }
    }

    fn list_alert(&self, name: &[u8]) {
        let (place, author, is_on) = {
            let state = lock(&self.configuration);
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
        self.page.list(&page::Item {
            id: &id_of(name),
            source: &shown(&place),
            origin,
            is_on,
            is_place: false,
        });
    }

    fn read_file(&self, path: &[u8], author: Author, configuration: &mut Configuration) {
        let Ok(text) = files::read(path) else {
            tracing::error!("Health configuration cannot read file '{}'.", shown(path));
            return;
        };
        let text = match nd_files::users_text(&text) {
            Ok(text) => text,
            Err(error) => {
                let name = shown(path);
                tracing::error!("Health configuration cannot read file '{name}': {error}.");
                return;
            }
        };
        for item in definition::read_file(text, path, self.settings.repeat()) {
            match item {
                Item::Problem(text) => tracing::error!("{}", shown(&text)),
                Item::Rule(rule) => {
                    let place = [format!("line={},file=", rule.line).as_bytes(), path].concat();
                    if check(&rule, 0, &place).is_ok() {
                        configuration.add(self.identify(*rule, author, place));
                    }
                }
            }
        }
    }

    /// The identity of a valid rule. The database gets the rule as it was written, without what it leaves out, with the next
    /// event at the latest.
    fn identify(&self, rule: Definition, author: Author, place: Vec<u8>) -> Identified {
        let rule = Identified::new(rule, author, place);
        self.definitions.add(rule.clone());
        rule
    }

    /// Does what somebody asks for on the configuration page.
    pub fn configure(&self, request: &Request<'_>) -> Answer {
        let Some(rest) = request.id.strip_prefix(ROOT) else {
            return message(REFUSED, "this is not the id of an alert");
        };
        let alert = rest.strip_prefix(':').unwrap_or_default().as_bytes();
        let is_stored = matches!(
            request.command,
            Command::Add | Command::Update | Command::Enable | Command::Disable
        );
        if is_stored && !request.is_saved {
            let name = if alert.is_empty() {
                request.added
            } else {
                alert
            };
            // before it is used: else it is gone after a restart
            if !name.is_empty() && !self.page.can_store(&id_of(name)) {
                return message(REFUSED, "the name of the alert is too long");
            }
        }
        if alert.is_empty() {
            self.configure_place(request)
        } else {
            self.configure_alert(alert, request)
        }
    }

    fn configure_place(&self, request: &Request<'_>) -> Answer {
        match request.command {
            Command::Add if request.added.is_empty() => {
                message(REFUSED, "a new alert needs a name")
            }
            Command::Add => self.add(request.added, request.payload, request.is_saved),
            Command::ToFile => self.to_file(request.added, request.payload),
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
        }
    }

    fn configure_alert(&self, alert: &[u8], request: &Request<'_>) -> Answer {
        let (form, is_on, can_be_on) = match lock(&self.configuration).configuration.get(alert) {
            Some(found) => (found.json(), found.is_on, found.has_rule_that_is_on()),
            None => {
                return message(UNKNOWN, "no alert prototype is available by the name given");
            }
        };
        match request.command {
            Command::Get => Answer {
                status: OK,
                form: Form::Json,
                text: form,
            },
            Command::Schema => message(NOT_IMPLEMENTED, "schema not implemented yet"),
            Command::ToFile => self.to_file(alert, request.payload),
            Command::Update => {
                match self.replace(alert, request.payload, request.is_saved, "update") {
                    Ok(was_disabled) => {
                        self.follow_user(alert, was_disabled);
                        message(self.status_of(alert), "updated")
                    }
                    Err(refused) => refused,
                }
            }
            Command::Disable if !is_on => message(OK, "already disabled"),
            Command::Disable => {
                self.switch_alert(alert, false);
                message(OK, "disabled")
            }
            Command::Enable if is_on => message(OK, "already enabled"),
            Command::Enable if !can_be_on => message(
                REFUSED,
                "all rules in this alert are disabled, so enabling the alert has no effect",
            ),
            Command::Enable => {
                self.switch_alert(alert, true);
                message(ACCEPTED, "enabled")
            }
            Command::Remove => {
                self.change(alert, |configuration| configuration.remove(alert));
                self.page.unlist(&id_of(alert));
                message(OK, "deleted")
            }
            Command::Test | Command::Add | Command::Restart => message(
                REFUSED,
                "action given is not supported for the prototype job",
            ),
        }
    }

    fn add(&self, name: &[u8], payload: &[u8], is_saved: bool) -> Answer {
        match self.replace(name, payload, is_saved, "add") {
            Ok(was_disabled) => {
                // this can switch it off
                self.list_alert(name);
                self.follow_user(name, was_disabled);
                message(self.status_of(name), "accepted")
            }
            Err(refused) => refused,
        }
    }

    fn status_of(&self, name: &[u8]) -> u16 {
        let state = lock(&self.configuration);
        let alert = state.configuration.get(name);
        if alert.is_some_and(|alert| alert.is_on) {
            ACCEPTED
        } else {
            ACCEPTED_BUT_OFF
        }
    }

    fn switch_alert(&self, name: &[u8], is_on: bool) {
        self.change(name, |configuration| {
            if let Some(alert) = configuration.get_mut(name) {
                alert.is_on = is_on;
            }
        });
        self.page.show(&id_of(name), is_on);
    }

    /// A user can switch the alert, or the place for new ones, while the rules of a change are prepared. The page knows that
    /// before it tells the alert, so a look after the rules are in place cannot miss it. It is repeated until the state that
    /// was read last is the one that was applied last.
    fn follow_user(&self, name: &[u8], mut was_disabled: bool) {
        let id = id_of(name);
        loop {
            let is_disabled = self.page.is_user_disabled(&id);
            if is_disabled == was_disabled {
                return;
            }
            was_disabled = is_disabled;
            let (is_on, can_be_on) = match lock(&self.configuration).configuration.get(name) {
                Some(alert) => (alert.is_on, alert.has_rule_that_is_on()),
                None => return,
            };
            if is_on == is_disabled && (is_disabled || can_be_on) {
                self.switch_alert(name, !is_disabled);
            }
        }
    }

    /// Changes the alert with this name, and then renews its alerts on all hosts.
    fn change(&self, name: &[u8], change: impl FnOnce(&mut Configuration)) {
        {
            let mut state = lock(&self.configuration);
            change(&mut state.configuration);
            let set = self.rules().with(name, state.configuration.get(name));
            self.put_in_use(set);
        }
        // Without the lock, so another change can come in between. The alerts get the rules of the last one all the same.
        self.renew(name);
    }

    /// Takes the rules of a payload into use. An alert that a user has switched off stays off, whatever its rules say.
    /// Returns whether it is.
    fn replace(
        &self,
        name: &[u8],
        payload: &[u8],
        is_saved: bool,
        action: &str,
    ) -> Result<bool, Answer> {
        let definitions = self
            .read_payload(name, payload, Need::Required, is_saved)
            .map_err(|error| {
                // A saved change has no caller who reads the answer. The reason stays out of the log: the texts of an alert
                // can be confidential.
                tracing::error!(
                    "HEALTH DYNCFG: rejected '{action}' of alert prototype '{}'",
                    shown(name)
                );
                message(REFUSED, error)
            })?;
        for (number, rule) in definitions.iter().enumerate() {
            check(rule, number, b"").map_err(|why| message(REFUSED, why))?;
        }

        let mut rules = Vec::with_capacity(definitions.len());
        for rule in definitions {
            let rule = self.identify(rule, Author::Dashboard, Vec::new());
            // at a start Cloud asks for those that it does not know
            if !lock(&self.configuration).is_loading {
                self.offer_definition(&rule.hash);
            }
            rules.push(rule);
        }
        let is_disabled = self.page.is_user_disabled(&id_of(name));
        self.change(name, |configuration| {
            configuration.replace(name, rules);
            if is_disabled && let Some(alert) = configuration.get_mut(name) {
                alert.is_on = false;
            }
        });
        Ok(is_disabled)
    }

    fn read_payload(
        &self,
        name: &[u8],
        payload: &[u8],
        need: Need,
        is_saved: bool,
    ) -> Result<Vec<Definition>, Vec<u8>> {
        let program = Program {
            own: &self.settings.script,
            is_saved,
        };
        let read = definition::read_payload(payload, name, need, program);
        for warning in &read.warnings {
            tracing::warn!("{}", shown(warning));
        }
        read.definitions
    }

    fn to_file(&self, name: &[u8], payload: &[u8]) -> Answer {
        match self.read_payload(name, payload, Need::Optional, false) {
            Ok(definitions) => Answer {
                status: OK,
                form: Form::Text,
                text: definition::write_file(&definitions),
            },
            Err(error) => message(REFUSED, error),
        }
    }

    /// Whether an alert of `health.d` that is on has this name. Those of `alerts.d` cannot have it then: both would be one alert
    /// on the dashboard and in Cloud. `None` while the files are read again.
    pub fn is_taken(&self, name: &[u8]) -> Option<bool> {
        let state = lock(&self.configuration);
        let alert = state.configuration.get(name);
        let is_taken = state.allowed.accepts(name) && alert.is_some_and(|alert| alert.is_on);
        (!state.is_loading).then_some(is_taken)
    }

    /// Calls `visit` with the first rule of each alert.
    pub(crate) fn each_alert(&self, mut visit: impl FnMut(&Definition)) {
        for (_, alert) in lock(&self.configuration).configuration.alerts() {
            visit(&alert.first().definition);
        }
    }
}
