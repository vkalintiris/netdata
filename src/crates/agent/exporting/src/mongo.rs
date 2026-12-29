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
            if documents.is_empty() {
                continue;
            }
            let count = documents.len() as u64;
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
        }
        queue.report(&environment);
    }
}
