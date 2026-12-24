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

// findSchedulers looks for cupsd in procfs. Any user can read these files, unless procfs is mounted with hidepid. If
// lastPID is still a cupsd, it does not look for more.
func findSchedulers(procfs string, lastPID int) []scheduler {
	if lastPID > 0 {
		if found, ok := readScheduler(procfs, lastPID); ok {
			return []scheduler{found}
		}
	}

	dir, err := os.Open(procfs)
	if err != nil {
		return nil
	}
	defer func() { _ = dir.Close() }()
	names, err := dir.Readdirnames(-1)
	if err != nil {
		return nil
	}
	var schedulers []scheduler
	for _, name := range names {
		if pid, err := strconv.Atoi(name); err == nil {
			if found, ok := readScheduler(procfs, pid); ok {
				schedulers = append(schedulers, found)
			}
		}
	}
	return schedulers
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

// isListening looks for the socket in the list of the kernel. The kernel has the path that the server gave, which can
// have other links in it.
func isListening(procfs, path string) bool {
	file, err := os.Stat(path)
	if err != nil {
		return false
	}
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return false
	}
	data, err := os.ReadFile(filepath.Join(procfs, "net", "unix"))
	if err != nil {
		return false
	}
	for line := range strings.Lines(string(data)) {
		// Num RefCount Protocol Flags Type St Inode Path
		fields := strings.Fields(line)
		if len(fields) != 8 || filepath.Base(fields[7]) != filepath.Base(resolved) {
			continue
		}
		flags, err := strconv.ParseUint(fields[3], 16, 32)
		if err != nil || flags&acceptsConnections == 0 {
			continue
		}
		if listening, err := os.Stat(fields[7]); err == nil && os.SameFile(listening, file) {
			return true
		}
	}
	return false
}
