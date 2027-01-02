// SPDX-License-Identifier: GPL-3.0-or-later
//! The message ids in the logs of both sides.

use std::sync::Arc;

use nd_stream_proto::handshake::HandshakeReason as Reason;
use nd_test::wait_until;

use super::parent::{KEY, Options, Parent, RawChild, query};
use super::{RAW, fill};
use crate::send::tests::child::{Child, chart, conf};

/// The lines of this test binary that carry a message id, as the logs see them: with what their spans give.
#[derive(Clone, Default)]
struct Logged(Arc<parking_lot::Mutex<Vec<String>>>);

impl std::io::Write for Logged {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(line);
        if text.contains("msg_id") {
            self.0.lock().push(text.into_owned());
        }
        Ok(line.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logged {
    fn has(&self, what: &[&str]) -> bool {
        let lines = self.0.lock();
        lines
            .iter()
            .any(|line| what.iter().all(|part| line.contains(part)))
    }
}

#[test]
fn logs_of_both_sides_have_their_message_id() {
    // the subscriber takes the lines of the whole process
    nd_test::alone!(|| {
        let logged = Logged::default();
        let writer = logged.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        // the lines come from the threads of both daemons
        tracing::subscriber::set_global_default(subscriber).unwrap();
        let from_child = nd_log::msgid::STREAMING_FROM_CHILD;
        let to_parent = nd_log::msgid::STREAMING_TO_PARENT;

        let parent = Parent::new(Options::default());
        RawChild::new(&parent, &query(RAW).replace(KEY, RAW));
        let refused = [from_child, "code=403", "rejecting streaming connection"];
        wait_until("the refusal", || logged.has(&refused));
        assert!(logged.has(&[from_child, "code=403", "source=\"access\""]));

        let child = Child::new(conf(&parent.address.to_string()));
        // streaming starts with the first chart
        fill(&chart(&child.local, "a", 1), 10);
        wait_until("connected", || parent.receivers.connected() == 1);
        let connected = [from_child, "code=204", "a child is connected"];
        wait_until("the parent says so", || logged.has(&connected));
        assert!(logged.has(&[from_child, "source=\"access\"", "msg:'connected"]));
        let streaming = [to_parent, "streaming to a parent"];
        wait_until("the child says so", || logged.has(&streaming));

        child.sender.stop(&child.local, Reason::SHUTDOWN);
        let left = [to_parent, "sender disconnected from parent"];
        wait_until("the child leaves", || logged.has(&left));
        wait_until("the parent notes it", || {
            logged.has(&[from_child, "a child is disconnected"])
        });
    });
}
