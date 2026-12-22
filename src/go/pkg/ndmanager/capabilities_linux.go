// SPDX-License-Identifier: GPL-3.0-or-later

package ndmanager

import (
	"syscall"

	"golang.org/x/sys/unix"
)

// KeepCapabilitiesPrivate keeps the capabilities of this process from the programs it executes. nd-manager can grant
// only ambient capabilities, which children inherit, unlike those of a file. Without ambient capabilities it does
// nothing.
//
// Capabilities belong to threads, and the Go runtime has several before any Go code runs. AllThreadsSyscall changes all
// of them while no new one can appear, and later ones copy the thread that creates them. It does not know the threads of
// C code, so in a binary built with cgo it does nothing and returns ENOTSUP.
func KeepCapabilitiesPrivate() error {
	if !hasAmbientCapabilities() {
		return nil
	}
	_, _, errno := syscall.AllThreadsSyscall6(unix.SYS_PRCTL,
		unix.PR_CAP_AMBIENT, unix.PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0, 0)
	if errno != 0 {
		return errno
	}
	return nil
}

// hasAmbientCapabilities asks for the calling thread, which speaks for all of them: they copied the set of the thread
// that called execve.
func hasAmbientCapabilities() bool {
	const setSize = 64 // the kernel keeps a set in this many bits
	for capability := uintptr(0); capability < setSize; capability++ {
		isSet, _, errno := unix.RawSyscall6(unix.SYS_PRCTL,
			unix.PR_CAP_AMBIENT, unix.PR_CAP_AMBIENT_IS_SET, capability, 0, 0, 0)
		// EINVAL ends the capabilities the kernel knows. Linux before 4.3 has no ambient ones and knows none here.
		if errno != 0 {
			return false
		}
		if isSet == 1 {
			return true
		}
	}
	return false
}
