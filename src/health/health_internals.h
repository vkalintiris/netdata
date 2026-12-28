// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_INTERNALS_H
#define NETDATA_HEALTH_INTERNALS_H

#include "health.h"
#include "health-rust.h"
#include "daemon/rust-bytes.h"
#include "alert-rules.h"

// a text of netdata_health_settings()
static inline const char *health_setting(nd_agent_bytes_t text) {
    return (const char *)text.data;
}

#endif //NETDATA_HEALTH_INTERNALS_H
