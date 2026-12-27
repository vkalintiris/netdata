// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_SQLITE_HEALTH_H
#define NETDATA_SQLITE_HEALTH_H

#include "database/rrd.h"
#include "sqlite3.h"

#define ALERT_TRANSITION_DELAY_LONG  (600)
#define ALERT_TRANSITION_DELAY_SHORT (10)
#define ALERT_TRANSITION_DELAY_NONE  (0)

struct sql_alert_transition_data;
struct sql_alert_config_data;
struct netdata_health_definition_t;
// Cloud hears of the transition later, when the alert has not changed again meanwhile.
void insert_alert_queue(RRDHOST *host, uint64_t health_log_id, int64_t unique_id, uint32_t alarm_id, nd_uuid_t *transition_id,
                        RRDCALC_STATUS old_status, RRDCALC_STATUS new_status, time_t trigger_time);
void sql_alert_store_config(const struct netdata_health_definition_t *d);
void sql_health_alarm_log2json(RRDHOST *host, BUFFER *wb, time_t after, const char *chart);
int health_migrate_old_health_log_table(char *table);
void sql_alert_transitions(
    DICTIONARY *nodes,
    time_t after,
    time_t before,
    const char *context,
    const char *alert_name,
    const char *transition,
    void (*cb)(struct sql_alert_transition_data *, void *),
    void *data,
    bool debug);

int sql_get_alert_configuration(
    DICTIONARY *configs,
    void (*cb)(struct sql_alert_config_data *, void *),
    void *data,
    bool debug __maybe_unused);

bool sql_find_alert_transition(const char *transition, void (*cb)(const char *machine_guid, const char *context, time_t alert_id, void *data), void *data);
void sql_alert_cleanup(bool cli);

int sql_alert_config_unittest(void);
#endif //NETDATA_SQLITE_HEALTH_H
