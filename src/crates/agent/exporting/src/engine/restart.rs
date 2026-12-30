// SPDX-License-Identifier: GPL-3.0-or-later
//! The task of one instance, started again when it panics, so that one bad batch or reply does not end an exporter
//! for as long as the daemon runs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinSet;

use super::{Environment, Queue, measured, sender};

/// The pause before the first restart; each further one doubles it.
const PAUSE_FIRST: Duration = Duration::from_secs(1);
/// The longest pause. A task that ran this long starts from the first pause again.
const PAUSE_MAX: Duration = Duration::from_secs(600);

fn spawn(tasks: &mut JoinSet<()>, queue: &Arc<Queue>, environment: &Environment) {
    #[cfg(feature = "mongodb")]
    if matches!(
        queue.instance.connector,
        crate::config::Connector::MongoDb { .. }
    ) {
        let sender = crate::mongo::sender(queue.clone(), environment.clone());
        tasks.spawn(measured(queue.clone(), sender));
        return;
    }
    let sender = sender(queue.clone(), environment.clone());
    tasks.spawn(measured(queue.clone(), sender));
}

/// Sends the batches of one instance. What waits in the queue survives a restart; the batch in hand does not, so that
/// one which makes the sender panic is not sent again.
pub(super) async fn supervised(queue: Arc<Queue>, environment: Environment) {
    // dropping the set stops the sender with its supervisor
    let mut tasks = JoinSet::new();
    let mut pause = PAUSE_FIRST;
    loop {
        spawn(&mut tasks, &queue, &environment);
        let started = Instant::now();
        let Some(Err(error)) = tasks.join_next().await else {
            return;
        };
        if started.elapsed() >= PAUSE_MAX {
            pause = PAUSE_FIRST;
        }
        tracing::error!(
            "EXPORTING: the exporter '{}' stopped, it is started again in {} s: {error}",
            queue.instance.name,
            pause.as_secs()
        );
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(PAUSE_MAX);
        // the notice for what waits was taken by the sender that is gone
        queue.ready.notify_one();
    }
}
