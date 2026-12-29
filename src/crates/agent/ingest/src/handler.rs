// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the plugins of `nd-process` over sessions.

use std::sync::Arc;

use nd_functions::{Link, Remote};
use nd_model::Hosts;
use nd_process::Stdin;
use nd_process::plugins::{End, Handler, Lines, Plugin, Report};
use tokio::sync::mpsc;

use crate::{Definers, Outward, Session, Stop};

/// What the daemon writes to a plugin: queued, so that the sender never waits for the plugin.
pub struct StdinLink(mpsc::UnboundedSender<Vec<u8>>);

impl Link for StdinLink {
    fn send(&self, message: Vec<u8>) -> bool {
        self.0.send(message).is_ok()
    }
    fn supports_progress(&self) -> bool {
        true
    }
}

/// What the daemon gives to each run of a plugin.
pub trait Connect: Send + Sync + 'static {
    type Out: Outward;
    /// `remote` is the provider of the functions and configurations of this run: hand it the results, and register them
    /// with it. It is closed when the run ends.
    fn connect(&self, plugin: &Plugin, remote: &Arc<Remote<StdinLink>>) -> Self::Out;
}

pub struct PluginHandler<C> {
    definers: Definers,
    hosts: Arc<Hosts>,
    connect: C,
}

impl<C: Connect> PluginHandler<C> {
    pub fn new(hosts: Arc<Hosts>, connect: C) -> Self {
        Self {
            definers: Definers::default(),
            hosts,
            connect,
        }
    }
}

impl<C: Connect> Handler for PluginHandler<C> {
    async fn serve(&self, plugin: &Plugin, lines: &mut Lines, stdin: &Stdin) -> Report {
        let Some(localhost) = self.hosts.localhost() else {
            return Report {
                collections: 0,
                end: End::Retry,
            };
        };
        let (sender, mut queued) = mpsc::unbounded_channel::<Vec<u8>>();
        let stdin = stdin.clone();
        // a task of its own: a plugin that does not read must not stop us from reading it
        let writer = tokio::spawn(async move {
            while let Some(message) = queued.recv().await {
                if stdin.write_all(&message).await.is_err() {
                    break;
                }
            }
        });
        let remote = Arc::new(Remote::new(StdinLink(sender)));
        let out = self.connect.connect(plugin, &remote);
        let mut session = Session::plugin(
            self.hosts.clone(),
            localhost,
            &plugin.filename,
            plugin.update_every,
            out,
        );
        session.share_definers(&self.definers);
        let mut end = End::Closed;
        let mut reply = Vec::new();
        while let Some(line) = lines.next().await {
            if let Err(stop) = session.feed(line, &mut reply) {
                end = match stop {
                    Stop::Disable => End::Disabled,
                    Stop::Exit => End::Closed,
                    Stop::Retry => End::Retry,
                    Stop::Protocol(why) => {
                        tracing::error!(plugin = %plugin.name, %why, "disconnecting the plugin");
                        End::ProtocolError
                    }
                };
                break;
            }
            // lines that are already there do not yield by themselves
            tokio::task::consume_budget().await;
        }
        let collections = session.collections();
        session.close();
        remote.close();
        // whoever still holds the provider keeps the queue open
        writer.abort();
        Report { collections, end }
    }
}
