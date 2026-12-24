// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"bytes"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/netdata/netdata/go/plugins/pkg/funcapi"
	"github.com/netdata/netdata/go/plugins/plugin/agent"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

type syncBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *syncBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(p)
}

func (b *syncBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

// The Function is registered without any collector, and only once the C plugin is not there.
func TestRegistration(t *testing.T) {
	(&fakeSystemd{units: goldenUnits()[:2]}).start(t)
	cPlugin := filepath.Join(t.TempDir(), cPluginFile)
	require.NoError(t, os.WriteFile(cPlugin, nil, 0o700))
	t.Setenv("NETDATA_PLUGINS_DIR", filepath.Dir(cPlugin))

	confDir := t.TempDir()
	require.NoError(t, os.WriteFile(filepath.Join(confDir, "test.conf"), nil, 0o600))
	a := agent.New(agent.Config{
		Name:            "test",
		PluginConfigDir: []string{confDir},
		ShutdownTimeout: time.Second,
		ProcessFunctions: []funcapi.ProcessFunctionProvider{newProvider(availability{
			systemdSeen: true,
		})},
	})
	output := &syncBuffer{}
	a.Out = output
	stdin, daemon := io.Pipe()
	defer stdin.Close()
	defer daemon.Close()
	a.In = stdin
	done := make(chan error, 1)
	go func() { done <- a.RunContext(t.Context()) }()
	defer func() {
		require.NoError(t, a.Terminate(t.Context()))
		require.NoError(t, <-done)
	}()

	// The availability is checked every second.
	time.Sleep(2500 * time.Millisecond)
	assert.NotContains(t, output.String(), FunctionName)

	require.NoError(t, os.Remove(cPlugin))
	const registration = `FUNCTION GLOBAL "systemd-list-units" 60 "View the status of systemd units" "top" 0x0013 100 3` + "\n"
	require.Eventually(t, func() bool { return strings.Contains(output.String(), registration) },
		10*time.Second, 10*time.Millisecond, output)

	_, err := io.WriteString(daemon, `FUNCTION call1 30 "systemd-list-units" "0x13" "test"`+"\n")
	require.NoError(t, err)
	require.Eventually(t, func() bool { return strings.Contains(output.String(), "FUNCTION_RESULT_END") },
		10*time.Second, 10*time.Millisecond)
	assert.Contains(t, output.String(), "FUNCTION_RESULT_BEGIN call1 200 application/json")
	assert.Contains(t, output.String(), `"default_sort_column":"priority"`)
}
