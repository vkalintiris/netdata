// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"errors"
	"os"
	"path/filepath"
)

// The places where cupsd listens on Linux and FreeBSD, on Linux with an old /var/run, and on macOS.
var defaultSockets = []string{
	"/run/cups/cups.sock",
	"/var/run/cups/cups.sock",
	"/private/var/run/cupsd",
}

const defaultServerURL = "http://localhost:631"

// serverURLs returns where the server can be. Like libcups, it prefers the socket.
func (c *Collector) serverURLs() []string {
	if c.URL != "" {
		return []string{c.URL}
	}
	for _, path := range c.sockets {
		if _, err := os.Stat(path); err == nil {
			return []string{"unix://" + path, defaultServerURL}
		}
	}
	return []string{defaultServerURL}
}

var errPluginInstalled = errors.New("the package netdata-plugin-cups has a plugin that monitors the local CUPS server. " +
	"Remove the package, or set 'url'")

// checkOtherPlugin refuses to monitor the local server if cups.plugin does that. Packages of version 2 can have both.
// The presence of the file decides, not whether it runs, because it can be off in netdata.conf on purpose.
func (c *Collector) checkOtherPlugin() error {
	dir := os.Getenv("NETDATA_PLUGINS_DIR")
	if c.URL != "" || dir == "" {
		return nil
	}
	if _, err := os.Stat(filepath.Join(dir, "cups.plugin")); err != nil {
		return nil
	}
	return errPluginInstalled
}
