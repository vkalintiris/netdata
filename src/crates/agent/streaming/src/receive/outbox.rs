// SPDX-License-Identifier: GPL-3.0-or-later
//! What waits to be sent to a child: requests for history, function calls, its node id and path. It is plain text, and
//! little of it.

use parking_lot::Mutex;
use tokio::sync::Notify;

/// A child that does not read is disconnected when so much waits for it. One message may go beyond, because the payload
/// of a function call can be larger.
const LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// The child does not read.
    Full,
    /// Its connection ended.
    Closed,
}

#[derive(Default)]
struct Inner {
    text: Vec<u8>,
    is_closed: bool,
}

#[derive(Default)]
pub(super) struct Outbox {
    inner: Mutex<Inner>,
    wake: Notify,
}

impl Outbox {
    /// Adds whole messages. They stay together.
    pub fn push(&self, messages: &[u8]) -> Result<(), Refused> {
        {
            let mut inner = self.inner.lock();
            if inner.is_closed {
                return Err(Refused::Closed);
            }
            if inner.text.len() >= LIMIT {
                return Err(Refused::Full);
            }
            inner.text.extend_from_slice(messages);
        }
        self.wake.notify_one();
        Ok(())
    }
    /// Everything, as soon as there is something. Only the connection calls it.
    pub async fn take(&self) -> Vec<u8> {
        loop {
            let text = std::mem::take(&mut self.inner.lock().text);
            if !text.is_empty() {
                return text;
            }
            self.wake.notified().await;
        }
    }
    pub fn close(&self) {
        let mut inner = self.inner.lock();
        inner.is_closed = true;
        inner.text = Vec::new();
    }
}
