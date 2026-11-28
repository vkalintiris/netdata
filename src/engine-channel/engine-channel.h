// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_ENGINE_CHANNEL_H
#define NETDATA_ENGINE_CHANNEL_H

#include "libnetdata/libnetdata.h"

#if defined(ENABLE_ENGINE_CHANNEL)

// The thread that owns the local channel to the engines, started from the
// static thread table.
void engine_channel_main(void *ptr);

typedef enum {
    // the channel owns the descriptor from here on
    ENGINE_CHANNEL_PASS_OK = 0,
    // no attached engine accepts link connections, or the channel is not running
    ENGINE_CHANNEL_PASS_NO_ENGINE,
    // too many connections are waiting to be sent to the engine
    ENGINE_CHANNEL_PASS_BUSY,
} ENGINE_CHANNEL_PASS;

// Hands a link connection to the engine that accepts them. Never blocks, and is
// safe to call from any thread at any time. Unless it returns ENGINE_CHANNEL_PASS_OK,
// the caller still owns fd.
ENGINE_CHANNEL_PASS engine_channel_pass_connection(
    int fd, const char *client_ip, const char *client_port, bool tls_available, bool tls_required);

#endif

#endif // NETDATA_ENGINE_CHANNEL_H
