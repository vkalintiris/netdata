// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package cups

import (
	"bytes"
	"os"
	"path/filepath"
	"strconv"
	"strings"
)

// findScheduler looks for cupsd in procfs. Any user can read these files, unless procfs is mounted with hidepid.
func findScheduler(procfs string, lastPID int) (scheduler, bool) {
	if lastPID > 0 {
		if found, ok := readScheduler(procfs, lastPID); ok {
			return found, true
		}
	}

	dir, err := os.Open(procfs)
	if err != nil {
		return scheduler{}, false
	}
	defer func() { _ = dir.Close() }()
	names, err := dir.Readdirnames(-1)
	if err != nil {
		return scheduler{}, false
	}
	for _, name := range names {
		if pid, err := strconv.Atoi(name); err == nil {
			if found, ok := readScheduler(procfs, pid); ok {
				return found, true
			}
		}
	}
	return scheduler{}, false
}

func readScheduler(procfs string, pid int) (scheduler, bool) {
	dir := filepath.Join(procfs, strconv.Itoa(pid))
	comm, err := os.ReadFile(filepath.Join(dir, "comm"))
	if err != nil || string(comm) != "cupsd\n" || isInContainer(dir) {
		return scheduler{}, false
	}
	// It is empty if the process has just ended.
	cmdline, err := os.ReadFile(filepath.Join(dir, "cmdline"))
	if err != nil || len(cmdline) == 0 {
		return scheduler{}, false
	}
	args := bytes.Split(cmdline, []byte{0})
	return scheduler{
		pid:           pid,
		exitsWhenIdle: hasOption(args[1:], 'l'),
	}, true
}

// hasOption returns whether cupsd has the option, which can be one of several in an argument.
func hasOption(args [][]byte, option byte) bool {
	for _, arg := range args {
		if len(arg) > 1 && arg[0] == '-' && arg[1] != '-' && bytes.IndexByte(arg[1:], option) >= 0 {
			return true
		}
	}
	return false
}

// isInContainer returns whether the process has a PID namespace below that of procfs, so that it is another server.
func isInContainer(dir string) bool {
	status, err := os.ReadFile(filepath.Join(dir, "status"))
	if err != nil {
		return false
	}
	for line := range strings.Lines(string(status)) {
		if pids, ok := strings.CutPrefix(line, "NSpid:"); ok {
			return len(strings.Fields(pids)) > 1
		}
	}
	return false
}

// acceptsConnections is the flag __SO_ACCEPTCON in /proc/net/unix.
const acceptsConnections = 0x10000

// isListening looks for the socket in the list of the kernel.
func isListening(procfs, path string) bool {
	data, err := os.ReadFile(filepath.Join(procfs, "net", "unix"))
	if err != nil {
		return false
	}
	for line := range strings.Lines(string(data)) {
		// Num RefCount Protocol Flags Type St Inode Path
		fields := strings.Fields(line)
		if len(fields) != 8 || fields[7] != path {
			continue
		}
		if flags, err := strconv.ParseUint(fields[3], 16, 32); err == nil && flags&acceptsConnections != 0 {
			return true
		}
	}
	return false
}
