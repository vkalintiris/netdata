// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_SQLITE_HEALTH_H
#define NETDATA_SQLITE_HEALTH_H

#include "database/rrd.h"
#include "sqlite3.h"

int health_migrate_old_health_log_table(char *table);
void sql_alert_cleanup(bool cli);
#endif //NETDATA_SQLITE_HEALTH_H
