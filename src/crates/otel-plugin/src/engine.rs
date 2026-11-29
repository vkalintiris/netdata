//! The plugin's engine: a node of the engine network, attached to the agent
//! through the engine channel (`netdata_engine_rt`).
//!
//! The engine is off by default because its links carry nothing yet: it
//! offers no service. It becomes on by default with the first service that
//! uses a link. Until then, the environment variable [`ENABLED_VARIABLE`]
//! turns it on. The variable is an escape hatch, not configuration:
//! `otel.yaml` has no option for it.

use std::ffi::OsStr;
use std::path::Path;

use anyhow::Context;

/// The environment variable that turns the engine on: `true` or `false`.
/// Unset means off.
pub const ENABLED_VARIABLE: &str = "NETDATA_OTEL_ENGINE_ENABLED";

/// The name of this engine in the agent's logs.
const NAME: &str = "otel-plugin";

/// The plugin's engine, or nothing when the engine is off.
///
/// The engine ends with the process: nothing shuts it down first. A link has
/// no graceful close yet, and the far side sees the closed connection either
/// way.
pub struct Engine {
    node: Option<netdata_engine_rt::Node>,
}

impl Engine {
    /// No engine.
    pub fn off() -> Engine {
        Engine { node: None }
    }

    /// Starts the engine when [`ENABLED_VARIABLE`] is `true`. The agent's
    /// channel socket is `<run_dir>/engine/channel.sock`. Must be called
    /// inside a tokio runtime.
    ///
    /// # Errors
    ///
    /// A value of the variable that is not valid, so that a mistyped value
    /// cannot leave the engine off unnoticed; and an engine that is on with
    /// no run directory, because it cannot find the agent.
    pub fn start(run_dir: Option<&Path>) -> anyhow::Result<Engine> {
        if !enabled(std::env::var_os(ENABLED_VARIABLE).as_deref())? {
            return Ok(Engine::off());
        }

        let run_dir = run_dir.with_context(|| {
            format!(
                "{ENABLED_VARIABLE} is true, but NETDATA_RUN_DIR is not set: \
                 the engine cannot find the agent's channel socket"
            )
        })?;

        let socket = run_dir.join("engine").join("channel.sock");

        tracing::info!(
            "the engine is on; the agent's channel socket is {}",
            socket.display()
        );
        let config = netdata_engine_rt::NodeConfig {
            socket,
            name: NAME.to_string(),
            manager: netdata_engine_link::ManagerConfig::default(),
        };
        let node = netdata_engine_rt::Node::spawn(config, netdata_engine_link::Services::new());

        Ok(Engine { node: Some(node) })
    }

    /// Waits until the engine stops, and says why. With the engine off it
    /// never completes.
    ///
    /// Nothing shuts the engine down while the plugin holds it, so every
    /// stop is a failure.
    pub async fn failed(&self) -> anyhow::Error {
        let Some(node) = &self.node else {
            return std::future::pending().await;
        };

        let reason = node.stopped().await;
        anyhow::anyhow!("the engine stopped: {reason}")
    }
}

/// Whether the engine is on, from the value of [`ENABLED_VARIABLE`].
fn enabled(value: Option<&OsStr>) -> anyhow::Result<bool> {
    let Some(value) = value else {
        return Ok(false);
    };
    let text = value
        .to_str()
        .with_context(|| format!("{ENABLED_VARIABLE} contains invalid UTF-8"))?;

    match text {
        "true" => Ok(true),
        "false" => Ok(false),
        other => {
            anyhow::bail!("invalid value for {ENABLED_VARIABLE}: '{other}': expected true or false")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_is_off_unless_the_variable_is_true() {
        assert!(!enabled(None).unwrap());
        assert!(!enabled(Some(OsStr::new("false"))).unwrap());
        assert!(enabled(Some(OsStr::new("true"))).unwrap());
    }

    #[test]
    fn a_value_that_is_not_valid_is_an_error_that_names_the_variable() {
        for value in ["no", "", "TRUE", "1"] {
            let error = enabled(Some(OsStr::new(value))).unwrap_err().to_string();
            assert!(
                error.contains(&format!("invalid value for {ENABLED_VARIABLE}")),
                "{error}"
            );
        }
    }
}
