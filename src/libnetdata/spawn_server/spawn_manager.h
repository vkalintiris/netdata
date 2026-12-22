// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_SPAWN_MANAGER_H
#define NETDATA_SPAWN_MANAGER_H

#include "../common.h"

// The client of nd-manager, the privileged process that starts the Netdata Agent on Linux.
// The Agent inherits a private channel and asks through it for the programs that need privileges.
// Protocol: src/crates/nd-manager/src/proto.rs

#if defined(OS_LINUX)

// Takes the inherited channel: makes it close-on-exec and removes its variables from the environment.
// Returns its descriptor, or -1 when this process was not started by nd-manager. Only the first call
// has an effect. Call it before creating threads, and before closing inherited descriptors.
int spawn_manager_init(void);

// Whether nd-manager starts this program (a file name) for us. This stays true if nd-manager dies:
// such a program must then fail to start, not run silently without its privileges.
bool spawn_manager_offers(const char *program);

#else

static inline int spawn_manager_init(void) { return -1; }
static inline bool spawn_manager_offers(const char *program __maybe_unused) { return false; }

#endif

#endif //NETDATA_SPAWN_MANAGER_H
