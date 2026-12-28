// SPDX-License-Identifier: GPL-3.0-or-later

#include "jsonwrap.h"
#include "jsonwrap-internal.h"
#include "health/health-rust.h"
#include "daemon/rust-bytes.h"

void query_target_summary_alerts_v2(BUFFER *wb, QUERY_TARGET *qt, const char *key) {
    buffer_json_member_add_array(wb, key);
    QUERY_ALERTS_COUNTS *z;

    DICTIONARY *dict = dictionary_create(DICT_OPTION_SINGLE_THREADED | DICT_OPTION_DONT_OVERWRITE_VALUE);
    for (long c = 0; c < (long) qt->instances.used; c++) {
        QUERY_INSTANCE *qi = query_instance(qt, c);
        RRDSET *st = query_instance_rrdset(qi);
        if (st) {
            rrdset_touch_last_accessed_time_s(st);
            CLEAN_HEALTH_ALERTS alerts = netdata_health_alerts_of_chart(st);
            health_foreach_alert(alerts, alert) {
                CLEAN_STRING *name = nd_string_of(alert->name);
                z = dictionary_set(dict, string2str(name), NULL, sizeof(*z));

                switch(alert->status) {
                    case NETDATA_HEALTH_STATUS_CLEAR:
                        z->clear++;
                        break;

                    case NETDATA_HEALTH_STATUS_WARNING:
                        z->warning++;
                        break;

                    case NETDATA_HEALTH_STATUS_CRITICAL:
                        z->critical++;
                        break;

                    default:
                    case NETDATA_HEALTH_STATUS_UNINITIALIZED:
                    case NETDATA_HEALTH_STATUS_UNDEFINED:
                    case NETDATA_HEALTH_STATUS_REMOVED:
                        z->other++;
                        break;
                }
            }
        }
    }
    dfe_start_read(dict, z)
        query_target_alerts_counts(wb, z, z_dfe.name, true);
    dfe_done(z);
    dictionary_destroy(dict);
    buffer_json_array_close(wb); // alerts
}
