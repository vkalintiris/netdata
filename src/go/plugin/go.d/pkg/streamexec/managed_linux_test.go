// SPDX-License-Identifier: GPL-3.0-or-later

package streamexec

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/ndexec"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/streamexec/streamexectest"
)

func TestManagedCommand(t *testing.T) {
	fake := streamexectest.NewFake(t)
	manager, client := ndmanagertest.New(t, "ndsudo")
	t.Cleanup(ndexec.SetManagerForTests(client))
	manager.Serve(map[string]string{"ndsudo": fake.Binary})
	s, err := New(Config[string]{
		Name: "fake",
		Start: func(ctx context.Context, stdout *os.File) (*ndexec.Process, error) {
			return ndexec.StartNDSudoProcess(ctx, ndexec.ProcessOptions{
				Stdout: stdout,
			}, "igt", "--test")
		},
		NewDecoder: recordDecoder,
		Timing:     testTiming,
	})
	require.NoError(t, err)
	stop := startRun(t, s)
	conn := fake.Accept(t)
	assert.Equal(t, []string{"igt", "--test"}, conn.Args)
	conn.Line(t, "record 1")
	waitLatest(t, s, "record 1")

	// The end of an instance is noticed, and it is replaced.
	conn.Exit(t, 1)
	conn = fake.Accept(t)
	conn.Line(t, "record 2")
	waitLatest(t, s, "record 2")

	// nd-manager can stop a command that writes nothing, which the plugin itself cannot.
	began := time.Now()
	stop()
	assert.Less(t, time.Since(began), testTiming.StallTimeout)
	conn.RequireExited(t)
}
