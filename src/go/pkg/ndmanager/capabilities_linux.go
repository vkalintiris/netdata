// SPDX-License-Identifier: GPL-3.0-or-later

package ndmanager

import (
	"errors"
	"syscall"

	"golang.org/x/sys/unix"
)

// KeepCapabilitiesPrivate keeps the capabilities of this process from the programs it executes. nd-manager can grant
// only ambient capabilities, which children inherit, unlike those of a file.
//
// Capabilities belong to threads, and the Go runtime has several before any Go code runs. AllThreadsSyscall changes all
// of them while no new one can appear, and later ones copy the thread that creates them. It does not know the threads of
// C code, so in a binary built with cgo it does nothing and returns ENOTSUP.
func KeepCapabilitiesPrivate() error {
	_, _, errno := syscall.AllThreadsSyscall6(unix.SYS_PRCTL,
		unix.PR_CAP_AMBIENT, unix.PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0, 0)
	// Linux before 4.3 has no ambient capabilities.
	if errno != 0 && !errors.Is(errno, unix.EINVAL) {
		return errno
	}
	return nil
}
