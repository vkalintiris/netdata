// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"os"
	"path/filepath"
	"strings"

	"github.com/netdata/netdata/go/plugins/pkg/hostinfo"

	"golang.org/x/sys/unix"
)

const cPluginFile = "systemd-units.plugin"

// availability decides whether to offer the Function. The Agent asks every second until the answer is yes, so this
// only looks at files.
type availability struct {
	pluginDirs  []string
	busSocket   string // empty if the address of the bus is configured
	bootedDir   string // exists if systemd is the init system of this mount namespace
	systemdSeen bool   // systemd answered on the bus when the plugin started
}

func newAvailability() availability {
	a := availability{
		// The Agent joins the additional directories with spaces.
		pluginDirs: append([]string{os.Getenv("NETDATA_PLUGINS_DIR")},
			strings.Fields(os.Getenv("NETDATA_USER_PLUGINS_DIRS"))...),
		bootedDir:   "/run/systemd/system",
		systemdSeen: hostinfo.SystemdVersion != 0,
	}
	if os.Getenv(busAddressEnv) == "" {
		a.busSocket = defaultBusSocket
	}
	return a
}

func (a availability) available() bool {
	if a.cPluginInstalled() {
		return false
	}
	if a.busSocket != "" && !exists(a.busSocket) {
		return false
	}
	// A container with the bus of its host does not have the directory.
	return a.systemdSeen || exists(a.bootedDir)
}

// cPluginInstalled reports whether the Agent can start the C plugin. The Agent keeps the last registration of a name
// and drops the Function when that plugin stops, so only one of the two may register it. If the C plugin is installed
// but disabled in netdata.conf, the user does not want the Function.
func (a availability) cPluginInstalled() bool {
	for _, dir := range a.pluginDirs {
		if dir == "" {
			continue
		}
		path := filepath.Join(dir, cPluginFile)
		if fi, err := os.Stat(path); err == nil && fi.Mode().IsRegular() && unix.Access(path, unix.X_OK) == nil {
			return true
		}
	}
	return false
}

func exists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}
