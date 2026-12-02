//! One record by its identity, for the `record` operation: found in its
//! file at whatever stage the file is in now ([`FileRows::locate`]) and read
//! whole, as `rows` reads a row ([`LogRow`]), with no value cut.

use super::cursor::NS_PER_S;
use super::fileset::FileSource;
use super::identity::{FileRows, PartTimes, RecordId};
use super::open;
use super::rows::{LogRow, read_rows, tail_columns};

/// Why a record's file could not be read.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RecordError(String);

/// The record `id` of `file`; `None` when the file does not hold it (another
/// file, or a rank or time the file has no row for).
///
/// Only the parts whose seconds reach the record's are read for their times:
/// a part without a row in that second holds no row of its time, so it adds
/// nothing to its rank. The tail is scanned only when the indexed parts do
/// not hold the record. Blocking.
pub fn read_record(file: &FileSource, id: &RecordId) -> Result<Option<LogRow>, RecordError> {
    if file.file.id != id.file {
        return Ok(None);
    }
    let second = id.timestamp_ns.div_euclid(NS_PER_S);

    let mut opens = Vec::with_capacity(file.indexed.len());
    let mut times = Vec::with_capacity(file.indexed.len());
    for part in &file.indexed {
        let reaches = i64::from(part.summary.min_timestamp_s) <= second
            && second <= i64::from(part.summary.max_timestamp_s);
        if !reaches {
            opens.push(None);
            times.push(None);
            continue;
        }
        let describe = || part.source.describe();
        let opened = open::try_open(&part.source)
            .map_err(|e| RecordError(format!("{}: cannot open: {e}", describe())))?;
        let timestamps = {
            let contents = opened
                .read()
                .map_err(|e| RecordError(format!("{}: cannot read: {e}", describe())))?;
            let reader = sfst::IndexReader::open_bytes(contents.bytes())
                .map_err(|e| RecordError(format!("{}: {e}", describe())))?;
            reader
                .time_column()
                .map_err(|e| RecordError(format!("{}: {e}", describe())))?
        };
        opens.push(Some(opened));
        times.push(Some(timestamps));
    }

    // A part that does not reach the record's second holds no row of its
    // time: it counts as a part without rows.
    let none = sfst::TimeColumn::whole(Vec::new());
    let mut parts = Vec::with_capacity(times.len() + 1);
    for timestamps in &times {
        parts.push(PartTimes::Indexed(timestamps.as_ref().unwrap_or(&none)));
    }
    let describe = |e: sfst::Error| RecordError(format!("{}: {e}", file.file.id.to_stem()));
    if let Some(at) = FileRows::new(id.file, parts.clone())
        .locate(id)
        .map_err(describe)?
    {
        let opened = opens[at.part]
            .as_ref()
            .expect("a part holding the record was read");
        let rows = read_rows(opened, &[(*id, at.position)]).map_err(|e| {
            RecordError(format!("{}: {e}", file.indexed[at.part].source.describe()))
        })?;
        return Ok(rows.into_iter().next());
    }

    let Some(tail) = &file.tail else {
        return Ok(None);
    };
    let scan = tail.scan(true).map_err(|e| {
        RecordError(format!(
            "{}: the write-ahead tail: {e}",
            tail.path.display()
        ))
    })?;
    let tail_times = scan.timestamps();
    parts.push(PartTimes::Tail(&tail_times));
    let Some(at) = FileRows::new(id.file, parts).locate(id).map_err(describe)? else {
        return Ok(None);
    };
    let Some(row) = scan.materialize_rows(&[at.position]).pop() else {
        return Ok(None);
    };
    Ok(Some(LogRow::new(
        *id,
        row.fields,
        tail_columns(&scan, at.position),
    )))
}
