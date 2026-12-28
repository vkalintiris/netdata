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

#endif //NETDATA_HEALTH_H
