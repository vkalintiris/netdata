//! The `otel-logs` Function (logs twin of `super::traces`): netdata wire types
//! (`wire`), the mapping to and from the wire-neutral `sfsq::logs` engine
//! (`adapter`), and the `FunctionHandler` glue (`handler`); and the
//! operations chosen by `op` (`ops`), with the dispatch between the two.
//! Declaration-only hub; its exports are re-exported by rpc/mod.rs and built
//! in pipeline.rs.

mod adapter;
mod handler;
mod ops;
mod wire;

pub(crate) use handler::OtelLogsHandler;
pub(crate) use ops::{FileSets, LogsFunction, LogsOpsHandler};
