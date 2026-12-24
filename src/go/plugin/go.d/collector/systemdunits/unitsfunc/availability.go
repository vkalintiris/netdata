// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"os"

	"github.com/netdata/netdata/go/plugins/pkg/hostinfo"
	"github.com/netdata/netdata/go/plugins/pkg/pluginconfig"
)

const cPluginFile = "systemd-units.plugin"

// availability decides whether to offer the Function. The Agent asks every second until the answer is yes, so this
// only looks at files.
type availability struct {
	busSocket   string // empty if the address of the bus is configured
	bootedDir   string // exists if systemd is the init system of this mount namespace
	systemdSeen bool   // systemd answered on the bus when the plugin started
}

func newAvailability() availability {
	a := availability{
		bootedDir:   "/run/systemd/system",
		systemdSeen: hostinfo.SystemdVersion != 0,
	}
	if os.Getenv(busAddressEnv) == "" {
		a.busSocket = defaultBusSocket
	}
	return a
}

func (a availability) available() bool {
	if cPluginInstalled() {
		return false
	}
	if a.busSocket != "" && !exists(a.busSocket) {
		return false
	}
	return a.hasSystemd()
}

// hasSystemd does not change while the plugin runs. A container with the bus of its host does not have the directory.
func (a availability) hasSystemd() bool { return a.systemdSeen || exists(a.bootedDir) }

// cPluginInstalled reports whether the Agent can start the C plugin. The Agent keeps the last registration of a name
// and drops the Function when that plugin stops, so only one of the two may register it. If the C plugin is installed
// but disabled in netdata.conf, the user does not want the Function.
func cPluginInstalled() bool {
	return pluginconfig.FindExternalPlugin(cPluginFile) != ""
}

func exists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}
