// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_ENGINE_CHANNEL_H
#define NETDATA_ENGINE_CHANNEL_H

#include "libnetdata/libnetdata.h"

#if defined(ENABLE_ENGINE_CHANNEL)

#include "engine-channel-proto.h"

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

// Gives the channel the parents of the agent's own host. The channel copies the
// snapshot, sends it to the attached engines when it differs from the last one it
// sent, and sends the latest one after every Welcome; so call it at every relevant
// event. It takes only the channel's mutex and never calls into streaming, so it
// may be called with streaming locks held (streaming first, channel second). Safe
// to call from any thread at any time, also before the thread starts.
void engine_channel_set_parents(const ENGINE_CHANNEL_PARENTS *parents);

// Streaming tells the channel that the agent now receives a host (its machine
// GUID), whose next hop is the agent at the other end of the stream (NULL when
// unknown), and that it no longer does. connection is the host's receiver
// connection number: a loss removes the host only when it carries the number of
// the gain the table holds. Both take only the channel's mutex and never call
// into streaming, so they may be called with streaming locks held (streaming
// first, channel second). Safe to call from any thread at any time, also before
// the thread starts and after it stops.
void engine_channel_node_gained(const ND_UUID *host_id, const ND_UUID *via, uint32_t hops, uint32_t connection);
void engine_channel_node_lost(const ND_UUID *host_id, uint32_t connection);

#endif

#endif // NETDATA_ENGINE_CHANNEL_H
