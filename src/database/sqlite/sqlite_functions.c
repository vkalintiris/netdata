// SPDX-License-Identifier: GPL-3.0-or-later

#include "sqlite_functions.h"
#include "daemon/common.h"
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

int sqlite_library_init(void)
{
    netdata_database_settings_t settings = sqlite_settings();
    return netdata_database_start(&settings) ? 0 : 1;
}

void sqlite_close_databases(void)
{
    if (!netdata_database_close_contexts())
        netdata_exit_leaves_database_open("context-meta.db was still in use");
    if (!netdata_database_close_meta())
        netdata_exit_leaves_database_open("netdata-meta.db was still in use");
}
