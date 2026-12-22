// SPDX-License-Identifier: GPL-3.0-or-later

package main

import (
	"runtime"
	"syscall"
)

// Fixed kernel ABI. x/sys/unix has these, but this module keeps to the standard library.
const (
	prGetSecurebits    = 0x1b // PR_GET_SECUREBITS
	secbitNoRoot       = 1 << 0
	secbitNoRootLocked = 1 << 1
)

// trustedByCaller reports whether nd-manager marked this exec as privileged by its caller, by locking SECBIT_NOROOT
// while leaving it clear. Only CAP_SETPCAP can set it, it survives exec and can never be cleared, and it cannot be
// forged against the host (a user may lock it inside a user namespace, but their uid 0 there has no privilege outside
// it). Any failure to read it counts as not trusted.
//
// Securebits are per thread, so the goroutine is pinned for the one call. The value is set by nd-manager before exec
// and copied to every thread the Go runtime clones, and nothing here ever changes it, so each thread would report the
// same; the lock just removes any doubt for the cost of one syscall.
func trustedByCaller() bool {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()

	bits, _, errno := syscall.Syscall6(syscall.SYS_PRCTL, prGetSecurebits, 0, 0, 0, 0, 0)
	if errno != 0 {
		return false
	}

	return bits&secbitNoRootLocked != 0 && bits&secbitNoRoot == 0
}
