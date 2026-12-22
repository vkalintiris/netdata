// SPDX-License-Identifier: GPL-3.0-or-later

//go:build !linux

package main

// trustedByCaller has no meaning off Linux, where there are no securebits and this plugin does not run privileged.
func trustedByCaller() bool { return false }
