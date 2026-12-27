// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_CONFIGURATION_H
#define NETDATA_HEALTH_CONFIGURATION_H

#include "health_internals.h"
#include "netdata-health-engine.h"

// Reads the files, and makes the configuration page anew. The alerts that exist stay: the caller then replaces them.
void health_configuration_load(void);

// Whether DynCfg can store a change of this id. The change must be refused before it is used: else it is gone after a restart.
bool health_dyncfg_can_store(const char *id);

int dyncfg_health_cb(const char *transaction, const char *id, DYNCFG_CMDS cmd, const char *add_name,
                     BUFFER *payload, usec_t *stop_monotonic_ut, bool *cancelled,
                     BUFFER *result, HTTP_ACCESS access, const char *source, void *data);

#endif // NETDATA_HEALTH_CONFIGURATION_H
