// SPDX-License-Identifier: GPL-3.0-or-later

//go:build !linux

package ndexec

import (
	"context"
	"errors"
)

// InitManager does nothing: nd-manager exists only on Linux.
func InitManager() error { return nil }

// Managed reports false: nd-manager exists only on Linux.
func Managed(string) bool { return false }

// ManagedRunFailed reports false: nd-manager exists only on Linux.
func ManagedRunFailed(string, error) bool { return false }

func startManagedProcess(context.Context, ProcessOptions, string, []string) (*Process, error) {
	return nil, errors.New("nd-manager is unsupported on this platform")
}
