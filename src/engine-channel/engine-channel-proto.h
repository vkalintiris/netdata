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
    ENGINE_CHANNEL_BODY_VALIDATE_STREAM_KEY,
    ENGINE_CHANNEL_BODY_PARENTS,
    ENGINE_CHANNEL_BODY_STREAM_KEY_VERDICT,
    ENGINE_CHANNEL_BODY_NODES,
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
    // as configured; the files may not exist
    const char *certificate_path;
    const char *key_path;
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

// Values of Parent.Links; they are the wire values.
typedef enum {
    ENGINE_CHANNEL_LINKS_UNKNOWN = 0,
    ENGINE_CHANNEL_LINKS_YES = 1,
    ENGINE_CHANNEL_LINKS_NO = 2,
} ENGINE_CHANNEL_LINKS;

// NULL strings are sent as empty ones.
typedef struct {
    const char *destination;
    bool tls;
    bool connected;
    const char *address;
    ENGINE_CHANNEL_LINKS links;
    const char *machine_guid;
} ENGINE_CHANNEL_PARENT;

typedef struct {
    // a secret: never log it
    const char *api_key;
    const ENGINE_CHANNEL_PARENT *parents;
    size_t count;
    bool verify_certificate;
    bool verify_server_name;
    const char *ca_file;
    const char *ca_path;
} ENGINE_CHANNEL_PARENTS;

// Decoded strings are allocated; engine_channel_frame_cleanup() frees them.
typedef struct {
    // a secret: never log it
    char *api_key;
    char *machine_guid;
    char *client_ip;
    // a string held a NUL byte, so it cannot be compared as a C string
    bool malformed;
} ENGINE_CHANNEL_VALIDATE_STREAM_KEY;

typedef struct {
    bool accepted;
    const char *reason;
} ENGINE_CHANNEL_STREAM_KEY_VERDICT;

// One host this agent receives by streaming, or the end of one. NULL strings are
// sent as empty ones.
typedef struct {
    const char *machine_guid;
    bool present;
    // the next hop toward the host; NULL when unknown
    const char *via;
    uint32_t hops;
} ENGINE_CHANNEL_NODE;

typedef struct {
    const ENGINE_CHANNEL_NODE *nodes;
    size_t count;
    // this frame ends the whole set
    bool complete;
} ENGINE_CHANNEL_NODES;

typedef struct {
    uint64_t id;
    ENGINE_CHANNEL_BODY body;
    union {
        ENGINE_CHANNEL_HELLO hello;
        ENGINE_CHANNEL_WELCOME welcome;
        ENGINE_CHANNEL_REFUSED refused;
        ENGINE_CHANNEL_CONNECTION connection;
        ENGINE_CHANNEL_PARENTS parents;
        ENGINE_CHANNEL_VALIDATE_STREAM_KEY validate_stream_key;
        ENGINE_CHANNEL_STREAM_KEY_VERDICT stream_key_verdict;
        ENGINE_CHANNEL_NODES nodes;
    };
} ENGINE_CHANNEL_FRAME;

// Decodes one Frame message (without its length prefix). Only the engine-to-agent
// bodies carry fields here; for the agent-to-engine bodies only the kind is
// reported. Returns false when the bytes do not decode. A decoded frame must be
// passed to engine_channel_frame_cleanup().
bool engine_channel_frame_decode(const void *data, size_t len, ENGINE_CHANNEL_FRAME *frame);

// Frees what engine_channel_frame_decode() allocated.
void engine_channel_frame_cleanup(ENGINE_CHANNEL_FRAME *frame);

// Encodes one Frame, with its 4-byte big-endian length prefix, into a buffer
// allocated with mallocz(). Returns NULL on failure.
char *engine_channel_frame_encode(const ENGINE_CHANNEL_FRAME *frame, size_t *len);

#ifdef __cplusplus
}
#endif

#endif // NETDATA_ENGINE_CHANNEL_PROTO_H
