// SPDX-License-Identifier: GPL-3.0-or-later
//! Long work for somebody who can end it: `src/web/api/promql/operations-rust.c`. The caller may hold no lock that the work of
//! another operation waits for.

agent_types! {
    /// Work that goes on.
    PROMQL_OPERATION = struct promql_operation;
}

unsafe extern "C" {
    /// Begins an operation, which nothing but the end of the Agent stops. Returns null when the Agent ends already. The caller owns
    /// it and ends it with `nd_agent_operation_end`. The Agent does not end before that.
    ///
    /// Takes the lock of the operations inside.
    pub fn nd_agent_operation_begin() -> *mut PROMQL_OPERATION;

    /// The flag that another thread sets when the work has to end. It is valid as long as the operation, and changes only
    /// atomically. Takes no lock.
    pub fn nd_agent_operation_stop(operation: *mut PROMQL_OPERATION) -> *mut bool;

    /// Ends and frees an operation. Takes the lock of the operations inside.
    pub fn nd_agent_operation_end(operation: *mut PROMQL_OPERATION);
}
