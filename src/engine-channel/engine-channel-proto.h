// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_ENGINE_CHANNEL_PROTO_H
#define NETDATA_ENGINE_CHANNEL_PROTO_H

#include "libnetdata/libnetdata.h"

#ifdef __cplusplus
extern "C" {
#endif

// The frame bodies of proto/channel.proto. NONE means the oneof was unset after
// decoding: either no body or one this agent does not know.
typedef enum {
    ENGINE_CHANNEL_BODY_NONE = 0,
    ENGINE_CHANNEL_BODY_HELLO,
    ENGINE_CHANNEL_BODY_WELCOME,
    ENGINE_CHANNEL_BODY_REFUSED,
    ENGINE_CHANNEL_BODY_UNSUPPORTED,
    ENGINE_CHANNEL_BODY_CONNECTION,
} ENGINE_CHANNEL_BODY;

// Values of Refused.Reason; they are the wire values.
typedef enum {
    ENGINE_CHANNEL_REFUSED_UNSPECIFIED = 0,
    ENGINE_CHANNEL_REFUSED_VERSION = 1,
    ENGINE_CHANNEL_REFUSED_LINKS_TAKEN = 2,
    ENGINE_CHANNEL_REFUSED_TOO_MANY_ENGINES = 3,
} ENGINE_CHANNEL_REFUSED_REASON;

#define ENGINE_CHANNEL_NAME_MAX 64

typedef struct {
    uint32_t version_min;
    uint32_t version_max;
    // truncated to fit, always terminated
    char name[ENGINE_CHANNEL_NAME_MAX + 1];
    bool accepts_links;
} ENGINE_CHANNEL_HELLO;

typedef struct {
    uint32_t version;
    const char *machine_guid;
    const char *hostname;
    const char *agent_version;
} ENGINE_CHANNEL_WELCOME;

typedef struct {
    ENGINE_CHANNEL_REFUSED_REASON reason;
    uint32_t version_min;
    uint32_t version_max;
} ENGINE_CHANNEL_REFUSED;

// The descriptor of the connection is not part of the message; it travels as
// ancillary data with the frame's first byte.
typedef struct {
    const char *client_ip;
    const char *client_port;
    bool tls_available;
    bool tls_required;
} ENGINE_CHANNEL_CONNECTION;

typedef struct {
    uint64_t id;
    ENGINE_CHANNEL_BODY body;
    union {
        ENGINE_CHANNEL_HELLO hello;
        ENGINE_CHANNEL_WELCOME welcome;
        ENGINE_CHANNEL_REFUSED refused;
        ENGINE_CHANNEL_CONNECTION connection;
    };
} ENGINE_CHANNEL_FRAME;

// Decodes one Frame message (without its length prefix). Only the Hello body
// carries fields here; for the agent-to-engine bodies only the kind is reported.
// Returns false when the bytes do not decode.
bool engine_channel_frame_decode(const void *data, size_t len, ENGINE_CHANNEL_FRAME *frame);

// Encodes one Frame, with its 4-byte big-endian length prefix, into a buffer
// allocated with mallocz(). Returns NULL on failure.
char *engine_channel_frame_encode(const ENGINE_CHANNEL_FRAME *frame, size_t *len);

#ifdef __cplusplus
}
#endif

#endif // NETDATA_ENGINE_CHANNEL_PROTO_H
