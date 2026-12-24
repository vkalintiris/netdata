// SPDX-License-Identifier: GPL-3.0-or-later

//go:build !linux

package cups

// findScheduler finds nothing, so that the server gets requests in each cycle.
func findScheduler(string, int) (scheduler, bool) { return scheduler{}, false }

func isListening(string, string) bool { return false }
