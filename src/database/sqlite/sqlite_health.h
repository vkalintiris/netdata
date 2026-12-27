// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_SQLITE_HEALTH_H
#define NETDATA_SQLITE_HEALTH_H

#include "database/rrd.h"
#include "sqlite3.h"

struct netdata_health_definition_t;
void sql_alert_store_config(const struct netdata_health_definition_t *d);
int health_migrate_old_health_log_table(char *table);
void sql_alert_cleanup(bool cli);

int sql_alert_config_unittest(void);
#endif //NETDATA_SQLITE_HEALTH_H
