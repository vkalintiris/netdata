// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_ENGINE_CHANNEL_H
#define NETDATA_ENGINE_CHANNEL_H

#include "libnetdata/libnetdata.h"

#if defined(ENABLE_ENGINE_CHANNEL)

// The thread that owns the local channel to the engines, started from the
// static thread table.
void engine_channel_main(void *ptr);

#endif

#endif // NETDATA_ENGINE_CHANNEL_H
