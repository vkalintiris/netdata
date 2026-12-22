// SPDX-License-Identifier: GPL-3.0-or-later

// Package ndmanager asks nd-manager to run programs that need privileges this process does not have.
//
// nd-manager is the root process that starts the Netdata Agent on Linux. A program it starts can inherit a channel to
// it, and may ask over that channel for the programs nd-manager's policy lists for it. The protocol is defined by
// src/crates/nd-manager/src/proto.rs; src/libnetdata/spawn_server/spawn_manager.c is the client of the Agent.
//
// The package is empty on other platforms, which have no nd-manager.
package ndmanager
