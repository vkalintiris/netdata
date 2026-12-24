// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package cups

import (
	"net"
	"os"
	"path/filepath"
	"testing"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

func writeProcess(t *testing.T, procfs, pid, comm, cmdline, namespacePIDs string) {
	t.Helper()
	dir := filepath.Join(procfs, pid)
	require.NoError(t, os.MkdirAll(dir, 0o750))
	require.NoError(t, os.WriteFile(filepath.Join(dir, "comm"), []byte(comm+"\n"), 0o600))
	require.NoError(t, os.WriteFile(filepath.Join(dir, "cmdline"), []byte(cmdline), 0o600))
	status := "Name:\t" + comm + "\nPid:\t" + pid + "\nNSpid:\t" + namespacePIDs + "\n"
	require.NoError(t, os.WriteFile(filepath.Join(dir, "status"), []byte(status), 0o600))
}

func TestFindSchedulers(t *testing.T) {
	tests := map[string]struct {
		cmdline       string
		namespacePIDs string
		want          []scheduler
	}{
		"on demand": {
			cmdline:       "/usr/sbin/cupsd\x00-l\x00",
			namespacePIDs: "20",
			want: []scheduler{{
				pid:           20,
				exitsWhenIdle: true,
			}},
		},
		"always": {
			cmdline:       "/usr/sbin/cupsd\x00-f\x00-c\x00/etc/cups/local.conf\x00",
			namespacePIDs: "20",
			want: []scheduler{{
				pid: 20,
			}},
		},
		"in a container": {
			cmdline:       "/usr/sbin/cupsd\x00-l\x00",
			namespacePIDs: "20\t7",
		},
		"at its end": {
			namespacePIDs: "20",
		},
	}

	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			procfs := t.TempDir()
			require.NoError(t, os.Mkdir(filepath.Join(procfs, "net"), 0o750))
			writeProcess(t, procfs, "1", "init", "init\x00", "1")
			writeProcess(t, procfs, "20", "cupsd", test.cmdline, test.namespacePIDs)

			for _, lastPID := range []int{0, 1, 20, 99} {
				assert.Equal(t, test.want, findSchedulers(procfs, lastPID))
			}
		})
	}
	t.Run("two of them", func(t *testing.T) {
		procfs := t.TempDir()
		writeProcess(t, procfs, "20", "cupsd", "cupsd\x00-l\x00", "20")
		writeProcess(t, procfs, "21", "cupsd", "cupsd\x00-f\x00", "21")
		assert.Len(t, findSchedulers(procfs, 0), 2)
		assert.Len(t, findSchedulers(procfs, 21), 1)
	})
	t.Run("no procfs", func(t *testing.T) {
		assert.Empty(t, findSchedulers("/nonexistent", 0))
	})
}

func TestIsListening(t *testing.T) {
	dir, err := os.MkdirTemp("", "cups")
	require.NoError(t, err)
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	path := filepath.Join(dir, "cups.sock")
	listener, err := net.ListenUnix("unix", &net.UnixAddr{
		Name: path,
		Net:  "unix",
	})
	require.NoError(t, err)
	listener.SetUnlinkOnClose(false)

	assert.True(t, isListening("/proc", path))
	assert.False(t, isListening("/proc", path+"2"))

	link := filepath.Join(t.TempDir(), "link")
	require.NoError(t, os.Symlink(dir, link))
	assert.True(t, isListening("/proc", filepath.Join(link, "cups.sock")), "url has a link")
	require.NoError(t, listener.Close())
	require.FileExists(t, path)
	assert.False(t, isListening("/proc", path), "the file stays when nobody listens")
	assert.False(t, isListening("/nonexistent", path))
}
