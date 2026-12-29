// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_RUST_BYTES_H
#define NETDATA_RUST_BYTES_H

#include "libnetdata/libnetdata.h"
#include "netdata-agent.h"

// Texts of C for the functions of Rust. They are valid as long as the text of C is.

static inline nd_agent_bytes_t nd_bytes_of(const void *data, size_t len) {
    return (nd_agent_bytes_t){ .data = (const uint8_t *)data, .len = len };
}

static inline nd_agent_bytes_t nd_bytes_of_text(const char *text) {
    return nd_bytes_of(text, text ? strlen(text) : 0);
}

static inline nd_agent_bytes_t nd_bytes_of_string(STRING *string) {
    return nd_bytes_of(string2str(string), string_strlen(string));
}

static inline nd_agent_bytes_t nd_bytes_of_buffer(BUFFER *buffer) {
    return nd_bytes_of(buffer_tostring(buffer), buffer_strlen(buffer));
}

// NULL for an empty text.
static inline STRING *nd_string_of(nd_agent_bytes_t text) {
    return text.len ? string_strndupz((const char *)text.data, text.len) : NULL;
}

#endif
