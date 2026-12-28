// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_H
#define NETDATA_HEALTH_H 1

#include "database/rrd.h"

#define HEALTH_LOG_MINIMUM_HISTORY 86400

void health_plugin_init(void);
void health_plugin_destroy(void);

void health_plugin_reload(void);

void health_main(void *ptr);

const char *health_user_config_dir(void);
const char *health_stock_config_dir(void);

void health_load_config_defaults(void);

// Nothing is silenced before the file is loaded, which health_plugin_init() does.
void health_set_silencers_file(void);

// Health looks at a chart again in its next round over the hosts: it is new, or something of it changed that rules look at. After
// a change of its labels or its name, its alerts are made anew.
void health_chart_changed(RRDSET *st);
void health_chart_relabeled(RRDSET *st);

// A chart got its first name. The rule of an alert can name a chart, and health may have looked at this one before.
void health_chart_named(RRDSET *st);

#endif //NETDATA_HEALTH_H
