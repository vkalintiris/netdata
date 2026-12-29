// SPDX-License-Identifier: GPL-3.0-or-later

// SQL for the crate `netdata-agent`. The contract of each function is in src/crates/netdata-agent/src/sys/sql.rs.

#include "sqlite_functions.h"
#include "sqlite_metadata.h"
#include "netdata-agent.h"

// answers have fewer columns
#define MOST_COLUMNS 40

static const char *name_of(const char *path) {
    const char *slash = path ? strrchr(path, '/') : NULL;
    return slash ? slash + 1 : "a database";
}

// db: NULL when it may be closed already
static nd_agent_sql_end_t sql_failed(const char *name, sqlite3 *db, int rc, const char *what) {
    // a full disk would fill the log
    nd_log_limit_static_global_var(of_agent, 60, 0);
    nd_log_limit_static_global_var(of_others, 60, 0);
    nd_log_limit(db == db_meta ? &of_agent : &of_others, NDLS_DAEMON, NDLP_ERR, "SQL: %s: %s: %s, in: %s", name,
                 sqlite3_errstr(rc), db ? sqlite3_errmsg(db) : "", what);
    return rc == SQLITE_CORRUPT || rc == SQLITE_NOTADB ? ND_AGENT_SQL_END_DAMAGED : ND_AGENT_SQL_END_FAILED;
}

static nd_agent_sql_end_t statement_failed(sqlite3 *db, int rc, const char *sql) {
    return sql_failed(name_of(sqlite3_db_filename(db, NULL)), db, rc, sql);
}

// ----------------------------------------------------------------------------
// connections

sqlite3 *nd_agent_sql_of_agent(void) {
    return REQUIRE_HEALTH_DB_OPEN() ? db_meta : NULL;
}

sqlite3 *nd_agent_sql_reader_of_agent(void) {
    return REQUIRE_HEALTH_DB_OPEN() ? sql_metadata_open_reader() : NULL;
}

nd_agent_sql_end_t nd_agent_sql_open(const char *filename, bool is_reader, sqlite3 **connection) {
    sqlite3 *db = NULL;
    int rc;
    if(is_reader) {
        rc = sqlite3_open_v2(filename, &db, SQLITE_OPEN_READONLY, NULL);
        if(rc == SQLITE_OK)
            rc = sqlite3_busy_timeout(db, SQLITE_BUSY_DELAY_MS);
    }
    else {
        rc = sqlite3_open(filename, &db);
        if(rc == SQLITE_OK && configure_sqlite_database(db, 1, "alerts_config") != 0)
            rc = sqlite3_errcode(db) == SQLITE_OK ? SQLITE_ERROR : sqlite3_errcode(db);
        // a power cut must not take back what was told
        if(rc == SQLITE_OK)
            rc = sqlite3_exec(db, "PRAGMA synchronous=FULL", NULL, NULL, NULL);
    }

    *connection = NULL;
    if(rc != SQLITE_OK) {
        nd_agent_sql_end_t end = sql_failed(name_of(filename), db, rc, "opening it");
        sqlite3_close_v2(db);
        return end;
    }
    *connection = db;
    return ND_AGENT_SQL_END_DONE;
}

// ----------------------------------------------------------------------------
// statements

static int bind_cell(sqlite3_stmt *res, int param, const nd_agent_cell_t *cell) {
    switch(cell->kind) {
        case ND_AGENT_CELL_KIND_NUMBER:
            return sqlite3_bind_int64(res, param, cell->number);

        case ND_AGENT_CELL_KIND_REAL:
            return sqlite3_bind_double(res, param, cell->real);

        case ND_AGENT_CELL_KIND_TEXT:
            return sqlite3_bind_text(res, param, (const char *)cell->text.data, (int)cell->text.len, SQLITE_STATIC);

        case ND_AGENT_CELL_KIND_BYTES:
            return sqlite3_bind_blob(res, param, cell->text.data, (int)cell->text.len, SQLITE_STATIC);

        case ND_AGENT_CELL_KIND_NULL:
            break;
    }
    return sqlite3_bind_null(res, param);
}

// A column of numbers can have a text, and SQLite takes the number at its start.
static void read_number_in_text(sqlite3_stmt *res, int column, nd_agent_cell_t *cell) {
    // most texts have none: do not have SQLite look at each
    if(cell->text.len && cell->text.data[0] <= '9') {
        cell->number = sqlite3_column_int64(res, column);
        cell->real = sqlite3_column_double(res, column);
    }
}

static nd_agent_cell_t column_cell(sqlite3_stmt *res, int column) {
    nd_agent_cell_t cell = { .kind = ND_AGENT_CELL_KIND_NULL };
    switch(sqlite3_column_type(res, column)) {
        case SQLITE_INTEGER:
            cell.kind = ND_AGENT_CELL_KIND_NUMBER;
            cell.number = sqlite3_column_int64(res, column);
            break;

        case SQLITE_FLOAT:
            cell.kind = ND_AGENT_CELL_KIND_REAL;
            cell.real = sqlite3_column_double(res, column);
            break;

        case SQLITE_TEXT:
            cell.kind = ND_AGENT_CELL_KIND_TEXT;
            cell.text.data = sqlite3_column_text(res, column);
            cell.text.len = (size_t)sqlite3_column_bytes(res, column);
            read_number_in_text(res, column, &cell);
            break;

        case SQLITE_BLOB:
            cell.kind = ND_AGENT_CELL_KIND_BYTES;
            cell.text.data = sqlite3_column_blob(res, column);
            cell.text.len = (size_t)sqlite3_column_bytes(res, column);
            read_number_in_text(res, column, &cell);
            break;

        default:
            break;
    }
    return cell;
}

static nd_agent_sql_end_t run_statement(
    sqlite3 *db, sqlite3_stmt *res, const nd_agent_cell_t *values, size_t count, nd_agent_row_visitor_t visit, void *context,
    const nd_agent_poll_t *poll) {
    // A kept statement still has the values of its last run, and their texts are gone: each run has to give all of them. To clear
    // them after a run instead would have SQLite compile some statements again each time.
    if(count != (size_t)sqlite3_bind_parameter_count(res))
        return statement_failed(db, SQLITE_RANGE, sqlite3_sql(res));

    for(size_t i = 0; i < count; i++) {
        int rc = bind_cell(res, (int)i + 1, &values[i]);
        if(rc != SQLITE_OK)
            return statement_failed(db, rc, sqlite3_sql(res));
    }

    int rc;
    bool wants_more = true;
    if(poll)
        sqlite_ask_while_running(poll->go_on, poll->context);
    while((rc = sqlite3_step_monitored(res)) == SQLITE_ROW) {
        nd_agent_cell_t cells[MOST_COLUMNS];
        int columns = sqlite3_column_count(res);
        fatal_assert(columns <= (int)_countof(cells));
        for(int c = 0; c < columns; c++)
            cells[c] = column_cell(res, c);
        wants_more = visit(context, cells, (size_t)columns);
        if(!wants_more)
            break;
    }
    if(poll)
        sqlite_ask_while_running(NULL, NULL);

    if(!wants_more || rc == SQLITE_DONE || (poll && rc == SQLITE_INTERRUPT))
        return ND_AGENT_SQL_END_DONE;
    return statement_failed(db, rc, sqlite3_sql(res));
}

nd_agent_sql_end_t nd_agent_sql_run(
    sqlite3 *connection, nd_agent_bytes_t statement, sqlite3_stmt **place, bool is_of_thread, const nd_agent_cell_t *values,
    size_t count, nd_agent_row_visitor_t visit, void *context, const nd_agent_poll_t *poll) {
    sqlite3_stmt *res = place ? *place : NULL;
    if(!res) {
        CLEAN_CHAR_P *sql = strndupz((const char *)statement.data, statement.len);
        int rc = is_of_thread ? prepare_statement(connection, sql, &res) : simple_prepare_statement(connection, sql, &res);
        // SQLite is not asked any more when the Agent ends, and the connection may be closed
        if(rc == SQLITE_MISUSE)
            return sql_failed("a database", NULL, rc, sql);
        if(rc != SQLITE_OK)
            return statement_failed(connection, rc, sql);
        if(place)
            *place = res;
    }

    // Who writes may tell people of the row right after it, so it has to stay: METASYNC's transaction, which can fail, is on this
    // connection alone.
    bool writes = connection == db_meta && !sqlite3_stmt_readonly(res);
    if(writes)
        metadata_write_apart_begin();
    nd_agent_sql_end_t end = run_statement(connection, res, values, count, visit, context, poll);
    // This gives the last error again. A new one is that of a statement that its visitor stopped: it is committed only here.
    int rc = sqlite3_reset(res);
    if(end == ND_AGENT_SQL_END_DONE && rc != SQLITE_OK && rc != SQLITE_INTERRUPT)
        end = statement_failed(connection, rc, sqlite3_sql(res));
    if(writes)
        metadata_write_apart_end();

    if(!place)
        SQLITE_FINALIZE(res);
    return end;
}

void nd_agent_sql_free(sqlite3_stmt *statement) {
    SQLITE_FINALIZE(statement);
}
