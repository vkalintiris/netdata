// SPDX-License-Identifier: GPL-3.0-or-later
//! What users ask, as words. Nothing here knows which configurations there are.

use nd_functions::{Reply, status};
use nd_text::split::{Delimiters, split};

use crate::node::{Action, is_valid_id};

/// The command of a call to the config API: `action` (`tree` when empty), and the `path`, `id` and `name`
/// parameters. The error is the answer to give.
pub fn api_command(action: &str, path: &str, id: &str, name: &str) -> Result<String, Reply> {
    if action.is_empty() || action == "tree" {
        let path = if path.is_empty() { "/" } else { path };
        let quoted = |text: &str| text.replace(['\'', '"'], "_");
        return Ok(format!("config tree '{}' '{}'", quoted(path), quoted(id)));
    }
    let refuse = |text: &str| Reply::error(status::BAD_REQUEST, text);
    if !is_valid_id(id) {
        return Err(refuse("Invalid id"));
    }
    let action = Action::from_name(action.as_bytes()).ok_or_else(|| refuse("Invalid action"))?;
    if !action.takes_name() {
        return Ok(format!("config {id} {}", action.name()));
    }
    let (mut id, mut name) = (id, name);
    if action == Action::Test && name.is_empty() {
        (id, name) = split_test(id);
    }
    if !is_valid_id(name) {
        return Err(refuse("Invalid name"));
    }
    Ok(format!("config {id} {} {name}", action.name()))
}

/// `config <id> <command> [<name>]`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UserCommand {
    pub(crate) id: String,
    pub(crate) action: Action,
    /// Empty for a command without a name.
    pub(crate) name: String,
}

impl UserCommand {
    /// The error is what the user is told.
    pub fn parse(command: &str, has_payload: bool) -> Result<Self, &'static str> {
        let words = words(command);
        let get = |i: usize| words.get(i).map_or("", String::as_str);
        let (mut id, verb, mut name) = (get(1), get(2), get(3));
        if get(0) != "config" || id.is_empty() || words.len() < 3 {
            return Err("dyncfg functions intercept: this is not a dyncfg request");
        }
        let Some(action) = Action::from_name(verb.as_bytes()) else {
            return Err("dyncfg functions intercept: invalid command received");
        };
        if words.len() > max_words(Some(action)) {
            return Err("dyncfg functions intercept: unexpected words after the command");
        }
        if action.takes_name() {
            if action == Action::Test && name.is_empty() {
                (id, name) = split_test(id);
            }
            if name.is_empty() {
                return Err("dyncfg functions intercept: this action requires a name");
            }
        }
        if action.takes_payload() && !has_payload {
            return Err("dyncfg functions intercept: this action requires a payload");
        }
        if !action.takes_payload() && has_payload {
            return Err("dyncfg functions intercept: this action does not require a payload");
        }
        if action == Action::Add && (name.contains(':') || !is_valid_id(name)) {
            return Err("invalid job name");
        }
        Ok(Self {
            id: id.to_string(),
            action,
            name: name.to_string(),
        })
    }

    /// The job that an `add` makes.
    pub fn child(&self) -> Option<String> {
        (self.action == Action::Add).then(|| format!("{}:{}", self.id, self.name))
    }
}

/// What the Function `config` itself gets: the tree, and commands for which there is no `config <id>`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unrouted {
    Tree {
        path: String,
        id: Option<String>,
    },
    Command {
        id: String,
        /// `None` for an unknown one: the id is looked up first, for a better answer.
        action: Option<Action>,
        name: String,
    },
}

impl Unrouted {
    /// The error is what the user is told.
    pub fn parse(command: &str) -> Result<Self, &'static str> {
        let words = words(command);
        let get = |i: usize| words.get(i).map_or("", String::as_str);
        if get(0) != "config" || get(1).is_empty() {
            return Err("invalid function call, expected: config tree");
        }
        if get(1) == "tree" {
            let path = if get(2).is_empty() { "/" } else { get(2) };
            let id = Some(get(3)).filter(|id| !id.is_empty());
            if id.is_some_and(|id| !is_valid_id(id)) {
                return Err("invalid id given");
            }
            return Ok(Self::Tree {
                path: path.to_string(),
                id: id.map(str::to_string),
            });
        }
        let action = Action::from_name(get(2).as_bytes());
        if words.len() > max_words(action) {
            return Err("unexpected words after the command");
        }
        Ok(Self::Command {
            id: get(1).to_string(),
            action,
            name: get(3).to_string(),
        })
    }
}

/// The template and the name in the id of a job to test.
fn split_test(id: &str) -> (&str, &str) {
    id.rsplit_once(':').unwrap_or((id, "test"))
}

fn words(command: &str) -> Vec<String> {
    let mut line = command.as_bytes().to_vec();
    split(&mut line, Delimiters::Whitespace, 20)
        .into_iter()
        .map(|w| String::from_utf8_lossy(w).into_owned())
        .collect()
}

/// `config <id> <command>`, and a name for some.
fn max_words(action: Option<Action>) -> usize {
    if action.is_some_and(Action::takes_name) {
        4
    } else {
        3
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(command: &str, has_payload: bool) -> String {
        match UserCommand::parse(command, has_payload) {
            Ok(c) => format!("{} {} '{}' {:?}", c.id, c.action.name(), c.name, c.child()),
            Err(text) => text.replace("dyncfg functions intercept: ", ""),
        }
    }

    #[test]
    fn commands_of_users() {
        for (command, has_payload, expected) in [
            ("config a:b get", false, "a:b get '' None"),
            ("config a add j", true, "a add 'j' Some(\"a:j\")"),
            ("config a:j test", true, "a test 'j' None"),
            ("config a test", true, "a test 'test' None"),
            ("config a", false, "this is not a dyncfg request"),
            ("config a fly", false, "invalid command received"),
            (
                "config a get x",
                false,
                "unexpected words after the command",
            ),
            ("config a add", true, "this action requires a name"),
            ("config a add j", false, "this action requires a payload"),
            (
                "config a get",
                true,
                "this action does not require a payload",
            ),
            ("config a add j:k", true, "invalid job name"),
        ] {
            assert_eq!(parsed(command, has_payload), expected, "{command}");
        }
    }

    #[test]
    fn commands_without_a_configuration() {
        let tree = |path: &str, id: Option<&str>| Unrouted::Tree {
            path: path.to_string(),
            id: id.map(str::to_string),
        };
        assert_eq!(Unrouted::parse("config tree"), Ok(tree("/", None)));
        let one = Unrouted::parse("config tree '/a' 'b'");
        assert_eq!(one, Ok(tree("/a", Some("b"))));
        assert!(Unrouted::parse("config").is_err());
        assert!(Unrouted::parse("config a get x").is_err());
        let unknown = Unrouted::parse("config a fly");
        assert!(matches!(
            unknown,
            Ok(Unrouted::Command { action: None, .. })
        ));
    }
}
