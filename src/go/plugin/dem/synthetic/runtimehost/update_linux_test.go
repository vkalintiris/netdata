// SPDX-License-Identifier: GPL-3.0-or-later

package runtimehost

import (
	"bytes"
	"context"
	"errors"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/netdata/netdata/go/plugins/internal/pgptest"
	"github.com/netdata/netdata/go/plugins/logger"
	"github.com/netdata/netdata/go/plugins/plugin/dem/synthetic/browserruntime"
	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

// followSetup is a store with the runtime of the Agent "before", in the process
// of the Agent "after", whose published runtime the fake network serves.
type followSetup struct {
	config   Config
	before   browserruntime.Release
	after    browserruntime.Release
	offline  atomic.Bool
	archives atomic.Int32
	requests atomic.Int32
}

func pairedRelease(t *testing.T, version string) (browserruntime.Release, []byte) {
	release, data := publishedBundle(t, version, 1)
	agent := useFixtureAgent(t, version)
	release.Format, release.Sequence, release.Agent = 2, 0, &agent
	return release, data
}

func newFollowSetup(t *testing.T, policy browserruntime.UpdatePolicy) *followSetup {
	t.Helper()
	s := &followSetup{config: DefaultConfig()}
	s.config.Mode = ModeManaged
	s.config.CachePath = filepath.Join(t.TempDir(), "store")
	var archive []byte
	s.before, archive = pairedRelease(t, "before")
	selectPublished(t, s.open(t), s.before, archive, policy)

	s.after, archive = pairedRelease(t, "after")
	s.config.ReleaseURL = "https://releases.example.invalid/after"
	key := pgptest.Key(t, 66)
	envelope, err := pgptest.Release(s.after, key)
	require.NoError(t, err)
	answers := map[string][]byte{
		browserruntime.ReleaseKeyringURL: pgptest.Public(t, key),
		s.config.ReleaseURL:              envelope,
		s.after.Manifest.Archive.URL:     archive,
	}
	previous := http.DefaultTransport
	http.DefaultTransport = releaseSetupTransport(func(r *http.Request) (*http.Response, error) {
		s.requests.Add(1)
		answer, ok := answers[r.URL.String()]
		if s.offline.Load() {
			return nil, errors.New("no network")
		}
		if !ok {
			return nil, errors.New("unexpected request")
		}
		if r.URL.String() == s.after.Manifest.Archive.URL {
			s.archives.Add(1)
		}
		return &http.Response{StatusCode: http.StatusOK, Body: io.NopCloser(bytes.NewReader(answer)), Request: r}, nil
	})
	t.Cleanup(func() { http.DefaultTransport = previous })
	return s
}

// open returns a store of the current Agent.
func (s *followSetup) open(t *testing.T) *browserruntime.Store {
	t.Helper()
	config, err := s.config.StoreConfig("")
	require.NoError(t, err)
	store, err := browserruntime.Open(config)
	require.NoError(t, err)
	t.Cleanup(func() { require.NoError(t, store.Close()) })
	return store
}

func (s *followSetup) host(t *testing.T) (*Host, *healthLog) {
	t.Helper()
	host := newTestHost(t, s.open(t))
	logs := &healthLog{}
	host.log = logger.NewWithWriter(logs)
	host.updateDelay = func(int, bool) time.Duration { return 0 }
	host.FollowAgent(s.config.ReleaseLoader("", true))
	return host, logs
}

// makeIncompatible rewrites the installed runtime as one of another execution contract.
func (s *followSetup) makeIncompatible(t *testing.T) {
	t.Helper()
	for _, name := range []string{
		"selection.json",
		filepath.Join("generations", s.before.Manifest.Archive.SHA256, "prepared.json"),
	} {
		path := filepath.Join(s.config.CachePath, name)
		data, err := os.ReadFile(path)
		require.NoError(t, err)
		changed := bytes.Replace(data, []byte(`"contract":2`), []byte(`"contract":1`), 1)
		require.NotEqual(t, data, changed)
		require.NoError(t, os.WriteFile(path, changed, 0600))
	}
}

func requireRuns(t *testing.T, host *Host, release browserruntime.Release) {
	t.Helper()
	use, err := host.BeginUse()
	require.NoError(t, err)
	require.Equal(t, release.Manifest.Identity(), use.Paths().Identity)
	content, err := os.ReadFile(use.Paths().EntryPoint)
	require.NoError(t, err)
	require.Equal(t, release.Manifest.Version, string(content))
	require.NoError(t, use.Finish(true))
}

func TestHostFollowsTheAgentWithoutARestart(t *testing.T) {
	s := newFollowSetup(t, browserruntime.AutomaticUpdates)
	host, logs := s.host(t)
	second, _ := s.host(t)
	requireRuns(t, host, s.before)
	require.Zero(t, s.requests.Load(), "nothing is downloaded at the start")
	inProgress, err := host.BeginUse()
	require.NoError(t, err)

	host.followAgent(t.Context())
	requireRuns(t, host, s.after)
	require.FileExists(t, inProgress.Paths().EntryPoint, "an execution in progress keeps its files")
	require.NoError(t, inProgress.Finish(true))
	require.Equal(t, int32(1), s.archives.Load())
	require.Equal(t, 1, strings.Count(logs.String(), "now use the runtime of Agent release after"))

	requireRuns(t, second, s.before)
	requests := s.requests.Load()
	second.followAgent(t.Context())
	requireRuns(t, second, s.after)
	host.followAgent(t.Context())
	require.Equal(t, requests, s.requests.Load(), "another process, or a new one, has nothing to download")
}

func TestHostReturnsToTheEarlierAgentWithoutNetwork(t *testing.T) {
	s := newFollowSetup(t, browserruntime.AutomaticUpdates)
	host, _ := s.host(t)
	host.followAgent(t.Context())
	require.NoError(t, host.Close())
	s.offline.Store(true)
	useFixtureAgent(t, "before")
	host, logs := s.host(t)
	requireRuns(t, host, s.after)
	host.followAgent(t.Context())
	requireRuns(t, host, s.before)
	require.NotContains(t, logs.String(), "failed")
}

func TestNewContractWakesWaitingJobs(t *testing.T) {
	s := newFollowSetup(t, browserruntime.AutomaticUpdates)
	s.makeIncompatible(t)
	host, _ := s.host(t)
	host.updateDelay = updateDelay // The first attempt is at once if jobs wait.
	require.ErrorIs(t, host.Ready(), browserruntime.ErrIncompatible)
	var retired atomic.Int32
	host.SubscribeDependencies(func(string, string) { retired.Add(1) })()
	woken := make(chan string, 1)
	unsubscribe := host.SubscribeDependencies(func(kind, name string) {
		if assert.NoError(t, host.Ready()) {
			woken <- kind + "/" + name
		}
	})
	defer unsubscribe()
	go host.Run(t.Context())
	select {
	case name := <-woken:
		require.Equal(t, DependencyKind+"/"+DependencyName, name)
	case <-time.After(10 * time.Second):
		t.Fatal("waiting jobs were not woken")
	}
	requireRuns(t, host, s.after)
	require.Zero(t, retired.Load())
}

func TestFailedUpdateIsLoggedOnceAndRetried(t *testing.T) {
	s := newFollowSetup(t, browserruntime.AutomaticUpdates)
	s.offline.Store(true)
	host, logs := s.host(t)
	var failures []int
	host.updateDelay = func(n int, ready bool) time.Duration {
		assert.True(t, ready)
		failures = append(failures, n)
		if n == 3 {
			s.offline.Store(false)
		}
		return 0
	}
	host.followAgent(t.Context())
	require.Equal(t, []int{0, 1, 2, 3}, failures)
	require.Equal(t, 1, strings.Count(logs.String(), "DEM runtime update failed"))
	require.Equal(t, 1, strings.Count(logs.String(), "DEM runtime update recovered"))
	requireRuns(t, host, s.after)
}

func TestManualUpdatesAreSilent(t *testing.T) {
	for name, prepare := range map[string]func(*testing.T, *followSetup){
		"compatible":   func(*testing.T, *followSetup) {},
		"incompatible": func(t *testing.T, s *followSetup) { s.makeIncompatible(t) },
	} {
		t.Run(name, func(t *testing.T) {
			s := newFollowSetup(t, browserruntime.ManualUpdates)
			prepare(t, s)
			host, logs := s.host(t)
			before := host.Ready()
			host.followAgent(t.Context())
			require.Zero(t, s.requests.Load())
			require.Empty(t, logs.String())
			require.Equal(t, before, host.Ready())
		})
	}
}

func TestOnlyAnInstalledRuntimeOfAReleaseIsFollowed(t *testing.T) {
	s := newFollowSetup(t, browserruntime.AutomaticUpdates)
	host, _ := s.host(t)
	require.NotNil(t, host.load)
	host = newTestHost(t, testStore(t))
	host.FollowAgent(s.config.ReleaseLoader("", true))
	require.Nil(t, host.load, "nothing is installed")
	useFixtureAgent(t, "")
	host, _ = s.host(t)
	require.Nil(t, host.load, "a build without a release has no published runtime")
	native := newUnavailable(ModeNative, errors.New("no payload"))
	native.FollowAgent(s.config.ReleaseLoader("", true))
	require.Nil(t, native.load)
}

func TestCloseStopsAnUpdate(t *testing.T) {
	s := newFollowSetup(t, browserruntime.AutomaticUpdates)
	host, logs := s.host(t)
	entered := make(chan struct{})
	host.FollowAgent(func(ctx context.Context) (browserruntime.VerifiedRelease, error) {
		close(entered)
		<-ctx.Done()
		return browserruntime.VerifiedRelease{}, ctx.Err()
	})
	go host.Run(context.Background())
	<-entered
	require.NoError(t, host.Close())
	require.Empty(t, logs.String(), "a stopped plugin is no failure")
	require.NoError(t, s.open(t).Uninstall(t.Context()), "the update released the installation")
}

func TestExecutionsContinueDuringTheChange(t *testing.T) {
	s := newFollowSetup(t, browserruntime.AutomaticUpdates)
	host, _ := s.host(t)
	ctx, cancel := context.WithCancel(t.Context())
	var jobs sync.WaitGroup
	for range 3 {
		jobs.Go(func() {
			for ctx.Err() == nil {
				use, err := host.BeginUse()
				if !assert.NoError(t, err) {
					return
				}
				assert.NoError(t, use.Finish(true))
			}
		})
	}
	host.followAgent(ctx)
	cancel()
	jobs.Wait()
	requireRuns(t, host, s.after)
}

func TestUpdateDelay(t *testing.T) {
	require.Zero(t, updateDelay(0, false))
	first := updateDelay(0, true)
	require.GreaterOrEqual(t, first, updateSettle)
	require.Less(t, first, 2*updateSettle)
	for failures, want := range map[int]time.Duration{
		1: 15 * time.Minute, 2: 30 * time.Minute, 7: 16 * time.Hour, 8: 24 * time.Hour, 1000: 24 * time.Hour,
	} {
		for _, ready := range []bool{true, false} {
			delay := updateDelay(failures, ready)
			require.GreaterOrEqual(t, delay, want)
			require.Less(t, delay, want+want/4)
		}
	}
}
