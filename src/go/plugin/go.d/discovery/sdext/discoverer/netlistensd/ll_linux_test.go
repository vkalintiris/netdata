// SPDX-License-Identifier: GPL-3.0-or-later

package netlistensd

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"

	"github.com/netdata/netdata/go/plugins/logger"
	"github.com/netdata/netdata/go/plugins/pkg/confopt"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
	"github.com/netdata/netdata/go/plugins/plugin/agent/discovery/sd/model"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/ndexec"
)

func TestLocalListenersExec_discoverThroughManager(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	dir := t.TempDir()
	helper := filepath.Join(dir, "local-listeners")
	require.NoError(t, os.WriteFile(helper, []byte("#!/bin/sh\necho \"$@\"\n"), 0o755))
	// Through nd-run, the helper would run without its privileges.
	t.Cleanup(ndexec.SetRunnerPathsForTests(filepath.Join(dir, "missing-nd-run"), ""))
	fake, client := ndmanagertest.New(t, "local-listeners")
	t.Cleanup(ndexec.SetManagerForTests(client))
	e := &localListenersExec{
		binPath: helper,
		timeout: 5 * time.Second,
	}

	fake.Serve(map[string]string{"local-listeners": helper})
	out, err := e.discover(t.Context())
	require.NoError(t, err)
	assert.Equal(t, "no-udp6 no-local no-inbound no-outbound no-namespaces\n", string(out))

	fake.Die()
	_, err = e.discover(t.Context())
	require.ErrorIs(t, err, ndmanager.ErrGone)
}

// managedDiscovery is a discoverer whose helper runs through a fake nd-manager.
type managedDiscovery struct {
	log    safeBuffer
	found  chan struct{} // gets a value for each successful run
	stop   context.CancelFunc
	exited chan struct{}
}

func startManagedDiscovery(t *testing.T, helper string, timeout time.Duration) *managedDiscovery {
	t.Helper()
	t.Setenv("NETDATA_PLUGINS_DIR", filepath.Dir(helper))
	d, err := NewDiscoverer(Config{Timeout: confopt.Duration(timeout)})
	require.NoError(t, err)
	ctx, stop := context.WithCancel(t.Context())
	m := &managedDiscovery{
		found:  make(chan struct{}),
		stop:   stop,
		exited: make(chan struct{}),
	}
	d.Logger = logger.NewWithWriter(&m.log)
	d.interval = 20 * time.Millisecond
	groups := make(chan []model.TargetGroup)
	go func() {
		defer close(m.exited)
		d.Discover(ctx, groups)
	}()
	go func() {
		for {
			select {
			case <-groups:
				select {
				case m.found <- struct{}{}:
				case <-ctx.Done():
				}
			case <-ctx.Done():
				return
			}
		}
	}()
	t.Cleanup(func() {
		stop()
		<-m.exited
	})
	return m
}

func (m *managedDiscovery) requireFound(t *testing.T) {
	t.Helper()
	select {
	case <-m.found:
	case <-m.exited:
		t.Fatalf("discovery ended for good: %s", m.log.String())
	case <-time.After(10 * time.Second):
		t.Fatalf("no successful run: %s", m.log.String())
	}
}

func managedLocalListeners(t *testing.T, script string) (*ndmanagertest.Manager, *ndmanager.Client, string) {
	t.Helper()
	helper := filepath.Join(t.TempDir(), "local-listeners")
	require.NoError(t, os.WriteFile(helper, []byte("#!/bin/sh\n"+script+"\n"), 0o755))
	fake, client := ndmanagertest.New(t, "local-listeners")
	t.Cleanup(ndexec.SetManagerForTests(client))
	return fake, client, helper
}

func TestDiscoverSurvivesFailuresOfTheManager(t *testing.T) {
	for name, tc := range map[string]struct {
		fail func(*ndmanagertest.Request)
		want string
	}{
		"refused": {fail: func(r *ndmanagertest.Request) { r.Refused("the caller already runs 64 programs") }, want: "64 programs"},
		"dropped": {fail: (*ndmanagertest.Request).Close, want: "nd-manager is gone"},
		"no answer": {
			fail: func(r *ndmanagertest.Request) {
				for !r.StopRequested() {
					time.Sleep(time.Millisecond)
				}
				time.Sleep(400 * time.Millisecond) // the next runs find that the previous one is not over
				r.Refused("late")
			},
			want: "did not answer in time",
		},
	} {
		t.Run(name, func(t *testing.T) {
			fake, client, helper := managedLocalListeners(t, "exit 0")
			client.SetAnswerTimeoutForTests(100 * time.Millisecond)
			m := startManagedDiscovery(t, helper, 5*time.Second)
			for range 3 {
				tc.fail(fake.Accept(t))
			}
			fake.Serve(map[string]string{"local-listeners": helper})
			m.requireFound(t)

			assert.Contains(t, m.log.String(), tc.want)
			assert.Equal(t, 1, strings.Count(m.log.String(), "level=warn"), "floods the log:\n%s", m.log.String())
		})
	}
}

// The manager can hang for longer than the timeout of the helper, which then is not to blame.
func TestDiscoverSurvivesAHungManager(t *testing.T) {
	fake, _, helper := managedLocalListeners(t, "exit 0")
	m := startManagedDiscovery(t, helper, 300*time.Millisecond)
	for range 7 {
		req := fake.Accept(t)
		req.WaitStop(t)
		req.Refused("late")
	}
	fake.Serve(map[string]string{"local-listeners": helper})
	m.requireFound(t)
}

// A reload starts the helper again while the old one takes its time to exit.
func TestDiscoverSurvivesAReload(t *testing.T) {
	fake, _, helper := managedLocalListeners(t, `[ -e "$0.old" ] && exit 0
touch "$0.old"
trap 'sleep 0.29; exit 0' TERM
sleep 1 & wait`)
	fake.Serve(map[string]string{"local-listeners": helper})
	old := startManagedDiscovery(t, helper, 5*time.Second)
	require.Eventually(t, func() bool {
		_, err := os.Stat(helper + ".old")
		return err == nil
	}, 5*time.Second, time.Millisecond)
	old.stop()
	<-old.exited

	startManagedDiscovery(t, helper, 5*time.Second).requireFound(t)
}
