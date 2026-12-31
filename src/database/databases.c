// SPDX-License-Identifier: GPL-3.0-or-later

#include "databases.h"
#include "daemon/common.h"
#include "daemon/daemon-shutdown-watcher.h"
#include "daemon/rust-bytes.h"
#include "netdata-database.h"

// inicfg_get() would add an option that the user does not have
static nd_agent_bytes_t text_setting(const char *name, const char *usual) {
    bool is_set = inicfg_exists(&netdata_config, CONFIG_SECTION_SQLITE, name);
    return nd_bytes_of_text(is_set ? inicfg_get(&netdata_config, CONFIG_SECTION_SQLITE, name, usual) : usual);
}

static long long number_setting(const char *name, long long usual) {
    bool is_set = inicfg_exists(&netdata_config, CONFIG_SECTION_SQLITE, name);
    return is_set ? inicfg_get_number(&netdata_config, CONFIG_SECTION_SQLITE, name, usual) : usual;
}

// The section [sqlite] of netdata.conf. https://www.sqlite.org/pragma.html has the values of each.
static netdata_database_settings_t sqlite_settings(void) {
    return (netdata_database_settings_t){
        // 0 | NONE | 1 | FULL | 2 | INCREMENTAL
        .auto_vacuum = text_setting("auto vacuum", "INCREMENTAL"),
        // 0 | OFF | 1 | NORMAL | 2 | FULL | 3 | EXTRA
        .synchronous = text_setting("synchronous", "NORMAL"),
        // DELETE | TRUNCATE | PERSIST | MEMORY | WAL | OFF
        .journal_mode = text_setting("journal mode", "WAL"),
        // 0 | DEFAULT | 1 | FILE | 2 | MEMORY
        .temp_store = text_setting("temp store", "MEMORY"),
        .journal_size_limit = number_setting("journal size limit", 16777216),
        // pages, or -kibibytes
        .cache_size = number_setting("cache size", -2000),
    };
}

int databases_start(void)
{
    netdata_database_settings_t settings = sqlite_settings();
    return netdata_database_start(&settings) ? 0 : 1;
}

bool databases_have_time_to_close(usec_t abort_ut)
{
    return !abort_ut || now_monotonic_usec() + DATABASES_CLOSE_SECONDS * USEC_PER_SEC < abort_ut;
}

uint64_t databases_ms_to_close(usec_t abort_ut)
{
    if (!abort_ut)
        return UINT64_MAX;

    usec_t until_ut = now_monotonic_usec() + DATABASES_RESERVE_SECONDS * USEC_PER_SEC;
    return until_ut < abort_ut ? (abort_ut - until_ut) / USEC_PER_MS : 0;
}

void databases_file_stays_open(const char *file, bool is_in_use)
{
    char reason[128];
    if (is_in_use)
        snprintfz(reason, sizeof(reason), "%s was still in use", file);
    else
        snprintfz(reason, sizeof(reason), "no time was left to close %s", file);
    netdata_exit_leaves_database_open(reason);
}

static bool are_left_open = false;

void databases_leave_open(const char *reason)
{
    __atomic_store_n(&are_left_open, true, __ATOMIC_RELAXED);
    netdata_exit_leaves_database_open(reason);
}

bool databases_are_left_open(void)
{
    return __atomic_load_n(&are_left_open, __ATOMIC_RELAXED);
}

void databases_close(void)
{
    if (databases_are_left_open()) {
        nd_log_daemon(
            NDLP_WARNING,
            "SQL: context-meta.db and netdata-meta.db are not closed, because the shutdown is running out of time. "
            "The next start replays their logs.");
        return;
    }

    usec_t abort_ut = watcher_shutdown_deadline_ut();
    netdata_database_closing_t closing = netdata_database_close_contexts(databases_ms_to_close(abort_ut));
    if (closing != NETDATA_DATABASE_CLOSING_DONE)
        databases_file_stays_open("context-meta.db", closing == NETDATA_DATABASE_CLOSING_IN_USE);

    closing = netdata_database_close_meta(databases_ms_to_close(abort_ut));
    if (closing != NETDATA_DATABASE_CLOSING_DONE)
        databases_file_stays_open("netdata-meta.db", closing == NETDATA_DATABASE_CLOSING_IN_USE);
}
