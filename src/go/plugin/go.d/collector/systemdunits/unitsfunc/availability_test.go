// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

func TestAvailability(t *testing.T) {
	tests := map[string]struct {
		files       map[string]os.FileMode // relative to the root of the test
		systemdSeen bool
		busAddress  bool
		want        bool
		noProvider  bool
	}{
		"systemd host":                     {files: map[string]os.FileMode{"bus": 0o600, "booted": 0o600}, want: true},
		"container with the bus of a host": {files: map[string]os.FileMode{"bus": 0o600}, systemdSeen: true, want: true},
		"configured bus address":           {files: map[string]os.FileMode{"booted": 0o600}, busAddress: true, want: true},
		"no bus":                           {files: map[string]os.FileMode{"booted": 0o600}},
		"bus without systemd":              {files: map[string]os.FileMode{"bus": 0o600}, noProvider: true},
		"nothing":                          {noProvider: true},
		"C plugin": {files: map[string]os.FileMode{
			"bus": 0o600, "booted": 0o600, "stock/systemd-units.plugin": 0o700,
		}},
		"C plugin in another directory": {files: map[string]os.FileMode{
			"bus": 0o600, "booted": 0o600, "user2/systemd-units.plugin": 0o700,
		}},
		"C plugin that the Agent cannot start": {files: map[string]os.FileMode{
			"bus": 0o600, "booted": 0o600, "stock/systemd-units.plugin": 0o600,
		}, want: true},
	}
	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			root := t.TempDir()
			for file, mode := range test.files {
				path := filepath.Join(root, file)
				require.NoError(t, os.MkdirAll(filepath.Dir(path), 0o700))
				require.NoError(t, os.WriteFile(path, nil, mode))
			}
			t.Setenv("NETDATA_PLUGINS_DIR", filepath.Join(root, "stock"))
			t.Setenv("NETDATA_USER_PLUGINS_DIRS", filepath.Join(root, "user1")+" "+filepath.Join(root, "user2"))
			if test.busAddress {
				t.Setenv(busAddressEnv, "tcp:host=localhost")
			} else {
				t.Setenv(busAddressEnv, "")
			}

			a := newAvailability()
			assert.Equal(t, "/run/systemd/system", a.bootedDir)
			a.bootedDir = filepath.Join(root, "booted")
			a.systemdSeen = test.systemdSeen
			if a.busSocket != "" {
				a.busSocket = filepath.Join(root, "bus")
			}
			assert.Equal(t, test.want, a.available())
			assert.Equal(t, test.noProvider, len(providers(a)) == 0)
		})
	}
}
