// SPDX-License-Identifier: GPL-3.0-or-later
//! MongoDB: each line of a batch is one document.

use std::sync::Arc;

use mongodb::Client;
use mongodb::bson::{Bson, Document};
use mongodb::options::ClientOptions;

use crate::config::Connector;
use crate::engine::{Environment, Queue};

fn documents(body: &[u8]) -> Vec<Document> {
    body.split(|&c| c == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let value: serde_json::Value = serde_json::from_slice(line)
                .inspect_err(|error| {
                    tracing::error!("EXPORTING: failed creating a BSON document: {error}");
                })
                .ok()?;
            match Bson::try_from(value) {
                Ok(Bson::Document(document)) => Some(document),
                _ => None,
            }
        })
        .collect()
}

async fn client(uri: &str) -> mongodb::error::Result<Client> {
    let mut options = ClientOptions::parse(uri).await?;
    options.app_name = Some("netdata".to_string());
    Client::with_options(options)
}

/// Inserts the batches of one instance. A batch that fails is dropped: part of it may be in the database already.
pub(crate) async fn sender(queue: Arc<Queue>, environment: Environment) {
    let instance = &queue.instance;
    let Connector::MongoDb {
        database,
        collection,
    } = &instance.connector
    else {
        return;
    };
    if collection.is_empty() {
        tracing::error!("EXPORTING: collection name is a mandatory MongoDB parameter");
        return;
    }
    let client = match client(&instance.destination).await {
        Ok(client) => client,
        Err(error) => {
            // the URI is not logged, it may hold credentials
            tracing::error!(
                "EXPORTING: cannot use the MongoDB URI of '{}': {error}",
                instance.name
            );
            return;
        }
    };
    let collection = client.database(database).collection::<Document>(collection);

    loop {
        queue.ready.notified().await;
        while let Some(batch) = queue.pop() {
            let documents = documents(&batch.body);
            let count = documents.len() as u64;
            // what is no document is gone, and counted as buffered
            let skipped = batch.metrics.saturating_sub(count);
            queue.count(|stats| stats.lost_metrics += skipped);
            if documents.is_empty() {
                queue.report(&environment);
                continue;
            }
            let size: u64 = documents
                .iter()
                .filter_map(|d| mongodb::bson::to_vec(d).ok())
                .map(|bytes| bytes.len() as u64)
                .sum();
            let inserted = tokio::time::timeout(instance.timeout, async {
                collection.insert_many(documents).await
            })
            .await;
            let error = match inserted {
                Ok(Ok(_)) => None,
                Ok(Err(error)) => Some(error.to_string()),
                Err(_) => Some("timed out".to_string()),
            };
            match error {
                None => queue.count(|stats| {
                    stats.writes += 1;
                    stats.reads += 1;
                    stats.sent_metrics += count;
                    stats.sent_bytes += size;
                }),
                Some(error) => {
                    tracing::error!("EXPORTING: failed to write to '{}': {error}", instance.name);
                    queue.count(|stats| {
                        stats.failures += 1;
                        stats.discards += 1;
                        stats.lost_metrics += count;
                        stats.lost_bytes += batch.body.len() as u64;
                    });
                }
            }
            queue.report(&environment);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::config::{Config, Section};
    use crate::encode::Batch;

    #[tokio::test]
    async fn what_is_not_inserted_is_lost() {
        // bound and not listening: a connection is refused, and nobody else gets the port
        let socket = tokio::net::TcpSocket::new_v4().expect("socket");
        socket
            .bind("127.0.0.1:0".parse().expect("address"))
            .expect("bind");
        let address = socket.local_addr().expect("address");
        let uri = format!("mongodb://{address}");
        let options = [
            ("enabled", "yes"),
            ("destination", &uri),
            ("database", "d"),
            ("collection", "c"),
            ("update every", "1"),
        ];
        let section = Section {
            name: "mongodb:x".to_string(),
            options: options
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .to_vec(),
        };
        let instance = Config::from_sections(&[section], "h").instances.remove(0);
        let queue = Arc::new(Queue::new(instance));
        let (sent, mut reports) = tokio::sync::mpsc::unbounded_channel();
        let environment = Environment {
            update_every: 1,
            tls: crate::tls_without_verification().expect("TLS settings"),
            report: Arc::new(move |report: crate::Report| {
                let _ = sent.send(report.stats);
            }),
            report_cpu: Arc::new(drop),
        };
        // the second line is no document
        for _ in 0..2 {
            queue.push(Batch {
                body: b"{\"a\": 1}\n{\"a\": nan}\n{\"a\": 2}\n".to_vec(),
                metrics: 3,
            });
        }
        let task = tokio::spawn(sender(queue, environment));
        // each batch of a backlog is reported
        let (first, second) = (reports.recv().await, reports.recv().await);
        let (first, second) = (first.expect("report"), second.expect("report"));
        assert_eq!((first.buffered_metrics, second.buffered_metrics), (6, 0));
        for stats in [first, second] {
            assert_eq!((stats.failures, stats.discards), (1, 1));
            assert_eq!((stats.sent_metrics, stats.lost_metrics), (0, 3));
        }
        task.abort();
    }
}
