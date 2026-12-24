// SPDX-License-Identifier: GPL-3.0-or-later

//go:build !linux

package cups

// findSchedulers finds nothing, so that the server gets requests in each cycle.
func findSchedulers(string, int) []scheduler { return nil }

func isListening(string, string) bool { return false }
