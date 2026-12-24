// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"fmt"
	"os"
	"slices"

	"github.com/netdata/netdata/go/plugins/pkg/pluginconfig"
)

// The places where cupsd listens on Linux and FreeBSD, on Linux with an old /var/run, and on macOS.
var defaultSockets = []string{
	"/run/cups/cups.sock",
	"/var/run/cups/cups.sock",
	"/private/var/run/cupsd",
}

const defaultNetworkURL = "http://localhost:631"

// serverURLs returns where the server can be. Like libcups, it prefers the socket.
func (c *Collector) serverURLs() []string {
	if c.URL != "" {
		return []string{c.URL}
	}
	for _, path := range c.sockets {
		if _, err := os.Stat(path); err == nil {
			return []string{"unix://" + path, c.networkURL}
		}
	}
	return []string{c.networkURL}
}

// isDefaultSocket returns whether the path leads to one of the places where the cupsd of this host listens.
func (c *Collector) isDefaultSocket(path string) bool {
	file, err := os.Stat(path)
	if err != nil {
		return false
	}
	return slices.ContainsFunc(c.sockets, func(socket string) bool {
		other, err := os.Stat(socket)
		return err == nil && os.SameFile(file, other)
	})
}

// checkOtherPlugin refuses to monitor the local server if the Agent can start cups.plugin for it. Whether it runs does
// not matter, because it can be off in netdata.conf on purpose.
func (c *Collector) checkOtherPlugin() error {
	if c.URL != "" {
		return nil
	}
	if path := pluginconfig.FindExternalPlugin("cups.plugin"); path != "" {
		return fmt.Errorf("%s is installed and monitors the local CUPS server. "+
			"Remove it and restart Netdata, or set 'url'", path)
	}
	return nil
}
