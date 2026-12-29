// SPDX-License-Identifier: GPL-3.0-or-later
//! The models in `ml.db`.

use std::ops::ControlFlow;
use std::time::Duration;

use nd_base::Seconds;
use nd_ml::storage::{
    ModelRow, SQL_ADD_MODEL, SQL_DELETE_MODELS, SQL_LOAD_MODELS, SQL_PRUNE_MODELS,
};
use nd_ml::{Batch, ModelStore, StoreError};
use nd_sqlite::rusqlite::{self, Row, ToSql, params, params_from_iter};
use nd_sqlite::{Conn, Database, ReaderError, column};
use parking_lot::Mutex;
use uuid::Uuid;

pub struct Models {
    database: Database,
    /// Reading does not wait for a batch that is written.
    reader: Mutex<Option<Conn>>,
}

fn row(row: &Row<'_>) -> ModelRow {
    let mut centers = [[0.0; 6]; 2];
    for (at, value) in centers.iter_mut().flatten().enumerate() {
        *value = column::double(row, 4 + at);
    }
    ModelRow {
        after: column::int64(row, 0),
        before: column::int64(row, 1),
        min_dist: column::double(row, 2),
        max_dist: column::double(row, 3),
        centers,
    }
}

fn write(conn: &Conn, batch: &Batch) -> rusqlite::Result<()> {
    for model in &batch.models {
        let id = model.dimension.as_bytes().as_slice();
        let new = &model.row;
        let head: [&dyn ToSql; 5] = [&id, &new.after, &new.before, &new.min_dist, &new.max_dist];
        let centers = new
            .centers
            .iter()
            .flatten()
            .map(|value| value as &dyn ToSql);
        let all = params_from_iter(head.into_iter().chain(centers));
        conn.execute(SQL_ADD_MODEL, all)?;
        conn.execute(SQL_DELETE_MODELS, params![id, model.delete_before])?;
    }
    if let Some(prune) = &batch.prune {
        let limit = i64::try_from(prune.limit).unwrap_or(i64::MAX);
        conn.execute(SQL_PRUNE_MODELS, params![prune.after, limit])?;
    }
    Ok(())
}

impl Models {
    pub fn new(database: Database) -> Self {
        Self {
            database,
            reader: Mutex::default(),
        }
    }

    pub fn close(&self, patience: Duration) {
        *self.reader.lock() = None;
        // what stays open is replayed from its log at the next start, and is logged
        let _ = self.database.close(patience);
    }
}

impl ModelStore for Models {
    fn load(
        &self,
        dimension: &Uuid,
        after: Seconds,
        limit: u32,
    ) -> Result<Vec<ModelRow>, StoreError> {
        let mut reader = self.reader.lock();
        let conn = match reader.take() {
            Some(conn) => conn,
            None => self.database.open_reader().map_err(|error| match error {
                ReaderError::Unavailable(_) => StoreError::Unavailable,
                _ => StoreError::Failed,
            })?,
        };
        let mut rows = Vec::new();
        let id = dimension.as_bytes().as_slice();
        let read = conn.query(SQL_LOAD_MODELS, params![id, after, limit], |found| {
            rows.push(row(found));
            ControlFlow::Continue(())
        });
        if let Err(error) = read {
            tracing::error!("ML: cannot read the models of a dimension: {error}");
            // the next one opens a connection, which is refused when the file is damaged
            return Err(StoreError::Failed);
        }
        *reader = Some(conn);
        Ok(rows)
    }

    fn store(&self, batch: &Batch) -> Result<(), StoreError> {
        let conn = self.database.lock().map_err(|_| StoreError::Unavailable)?;
        let stored: rusqlite::Result<()> = conn.transaction(|conn| write(conn, batch));
        stored.map_err(|error| {
            tracing::error!("ML: cannot store {} models: {error}", batch.models.len());
            StoreError::Failed
        })
    }
}

#[cfg(test)]
mod tests {
    use nd_ml::{NewModel, Prune};
    use nd_sqlite::{Config, Location, Settings, open_ml};

    use super::*;

    fn model(dimension: Uuid, after: i64) -> NewModel {
        NewModel {
            dimension,
            row: ModelRow {
                after,
                before: after + 50,
                min_dist: 0.5,
                max_dist: 2.5,
                centers: [
                    [1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
                    [7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
                ],
            },
            delete_before: 120,
        }
    }

    #[test]
    fn the_newest_models_come_back_and_old_ones_go() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new(Location::Directory(dir.path().into()), Settings::default());
        let models = Models::new(open_ml(&config).unwrap());
        let (one, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let batch = Batch {
            models: vec![
                model(one, 10),
                model(one, 100),
                model(one, 200),
                model(other, 5),
            ],
            prune: None,
        };
        models.store(&batch).unwrap();
        // the first one ended before 120
        let rows = models.load(&one, 0, 10).unwrap();
        assert_eq!(rows.iter().map(|r| r.after).collect::<Vec<_>>(), [100, 200]);
        assert_eq!(rows[1], model(one, 200).row);
        assert_eq!(models.load(&one, 0, 1).unwrap()[0].after, 200);
        assert_eq!(models.load(&Uuid::from_u128(3), 0, 9).unwrap(), []);

        let prune = Batch {
            models: Vec::new(),
            prune: Some(Prune {
                after: 150,
                limit: 100,
            }),
        };
        models.store(&prune).unwrap();
        assert_eq!(models.load(&one, 0, 10).unwrap().len(), 1);

        models.close(Duration::from_secs(1));
        assert_eq!(models.load(&one, 0, 1), Err(StoreError::Unavailable));
        assert_eq!(models.store(&batch), Err(StoreError::Unavailable));
    }
}
