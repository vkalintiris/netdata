// SPDX-License-Identifier: GPL-3.0-or-later

package streamexec

import (
	"context"
	"os"
	"syscall"
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/ndexec"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/streamexec/streamexectest"
)

func managedSource(t *testing.T) (*ndmanagertest.Manager, *Source[string]) {
	t.Helper()
	manager, client := ndmanagertest.New(t, "ndsudo")
	t.Cleanup(ndexec.SetManagerForTests(client))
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
	return manager, s
}

func TestManagedCommand(t *testing.T) {
	fake := streamexectest.NewFake(t)
	manager, s := managedSource(t)
	manager.Serve(map[string]string{"ndsudo": fake.Binary})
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

// A run can end before nd-manager answers. The command it asked for may start all the same, and no second one may run
// beside it.
func TestManagedInstancesDoNotOverlap(t *testing.T) {
	manager, s := managedSource(t)
	ctx, cancel := context.WithCancel(t.Context())
	done := make(chan error, 1)
	go func() { done <- s.Run(ctx, nil) }()
	first := manager.Accept(t)
	cancel()
	require.NoError(t, <-done)
	first.Started()

	ctx, cancel = context.WithCancel(t.Context())
	defer cancel()
	started, ended := goRun(ctx, s)
	requested := make(chan *ndmanagertest.Request)
	go func() { requested <- manager.Accept(t) }()
	select {
	case second := <-requested:
		second.Close()
		t.Fatal("a second instance was requested while the first one runs")
	case <-time.After(500 * time.Millisecond):
	}

	first.Exited(syscall.WaitStatus(syscall.SIGTERM))
	first.Close()
	second := <-requested
	second.Started()
	<-started
	cancel()
	second.WaitStop(t)
	second.Exited(syscall.WaitStatus(syscall.SIGTERM))
	require.NoError(t, <-ended)
}

func TestManagedRunEndsWhileThePreviousCommandLasts(t *testing.T) {
	manager, s := managedSource(t)
	run := func() error {
		ctx, cancel := context.WithTimeout(t.Context(), 100*time.Millisecond)
		defer cancel()
		return s.Run(ctx, nil)
	}
	require.NoError(t, run())
	manager.Accept(t)
	s.cfg.Timing.RestartDelayMin = time.Minute
	began := time.Now()
	require.NoError(t, run())
	assert.Less(t, time.Since(began), time.Second)
}
