// SPDX-License-Identifier: GPL-3.0-or-later

package browserruntime

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
)

var followRelease = ReleaseInstallOptions{Operation: FollowRelease}

func followFixture(version string) (AgentRelease, func(*testing.T) (Release, string)) {
	agent := pairFixture(version)
	return agent, func(t *testing.T) (Release, string) {
		return pairedBundleFixture(t, agent, pairInfoFixture(agent))
	}
}

func fixtureLoader(t *testing.T, release Release) func(context.Context) (VerifiedRelease, error) {
	return func(context.Context) (VerifiedRelease, error) { return verifyFixture(t, release) }
}

func noDiscovery(t *testing.T) func(context.Context) (VerifiedRelease, error) {
	return func(context.Context) (VerifiedRelease, error) {
		t.Error("unexpected release discovery")
		return VerifiedRelease{}, errors.New("unexpected release discovery")
	}
}

func requireSelected(t *testing.T, s *Store, release Release, previous *Release) {
	t.Helper()
	status, err := s.Inspect()
	require.NoError(t, err)
	require.Equal(t, &release, status.Release)
	if previous == nil {
		require.Nil(t, status.Recovery)
	} else {
		require.Equal(t, previous, status.Recovery.Previous)
		require.Nil(t, status.Recovery.Prepared)
	}
}

func TestFollowChangesToTheAgentAndBackWithoutNetwork(t *testing.T) {
	for _, contract := range []int{2, 1} {
		t.Run(fmt.Sprintf("contract %d before", contract), func(t *testing.T) {
			ctx := context.Background()
			path := filepath.Join(t.TempDir(), "store")
			oldAgent, oldBundle := followFixture("v3.0.0")
			newAgent, newBundle := followFixture("v3.1.0")
			first, archive := oldBundle(t)
			before := openPairFixture(t, path, oldAgent)
			installRelease(t, before, first, archive, AutomaticUpdates)
			running, err := before.AcquireSelected()
			require.NoError(t, err)
			if contract != 2 {
				record, err := before.readSelectionRecord()
				require.NoError(t, err)
				first.Manifest = setPersistedContract(t, before, first.Manifest, contract)
				record.Release = &first
				require.NoError(t, saveJSON(before.root, "selection.json", record))
			}

			after := openPairFixture(t, path, newAgent)
			second, archive := newBundle(t)
			candidate, err := after.BeginPublishedInstall(ctx, followRelease, fixtureLoader(t, second))
			require.NoError(t, err)
			require.NoError(t, candidate.Import(ctx, archive))
			require.NoError(t, candidate.Select(), "consumers of the replaced release do not block the change")
			require.NoError(t, candidate.Close())
			requireSelected(t, after, second, &first)
			status, err := after.Inspect()
			require.NoError(t, err)
			require.True(t, status.AutomaticUpdates, "following preserves the consent")
			require.NoError(t, running.Close())
			require.NoError(t, after.Sweep())
			requirePrepared(t, after, first.Manifest)

			candidate, err = after.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
			require.NoError(t, err)
			require.Nil(t, candidate, "the Agent has its runtime")

			// Back to the earlier Agent, whose own contract is the former one.
			if contract != 2 {
				first.Manifest = setPersistedContract(t, after, first.Manifest, 2)
				recovery, err := after.readPairRecovery()
				require.NoError(t, err)
				recovery.Previous.Release = &first
				require.NoError(t, after.savePairRecovery(recovery))
			}
			back := openPairFixture(t, path, oldAgent)
			candidate, err = back.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
			require.NoError(t, err)
			// The archive address of the fixture does not exist: nothing may ask for it.
			require.NoError(t, candidate.Download(ctx))
			require.NoError(t, candidate.Select())
			require.NoError(t, candidate.Close())
			requireSelected(t, back, first, &second)
			consumer, err := back.AcquireSelected()
			require.NoError(t, err)
			require.NoError(t, consumer.Close())
		})
	}
}

func TestFollowNeedsConsentAndAnInstallation(t *testing.T) {
	ctx := context.Background()
	agent, bundle := followFixture("v3.0.0")
	other, _ := followFixture("v3.1.0")
	path := filepath.Join(t.TempDir(), "store")
	s := openPairFixture(t, path, agent)
	_, err := s.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
	require.ErrorIs(t, err, ErrManualUpdates, "nothing is installed")

	release, archive := bundle(t)
	installRelease(t, s, release, archive, ManualUpdates)
	candidate, err := s.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
	require.NoError(t, err)
	require.Nil(t, candidate)
	next := openPairFixture(t, path, other)
	_, err = next.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
	require.ErrorIs(t, err, ErrManualUpdates)
	requireSelected(t, next, release, nil)

	options := followRelease
	options.Updates = AutomaticUpdates
	_, err = next.BeginPublishedInstall(ctx, options, noDiscovery(t))
	require.ErrorContains(t, err, "preserves the installed update policy")
	unpaired, _ := testStore(t)
	_, err = unpaired.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
	require.ErrorContains(t, err, "requires its release")
}

func TestExplicitInstallReplacesAnotherAgentsRuntime(t *testing.T) {
	path := filepath.Join(t.TempDir(), "store")
	agent, bundle := followFixture("v3.0.0")
	first, archive := bundle(t)
	installRelease(t, openPairFixture(t, path, agent), first, archive, ManualUpdates)
	agent, bundle = followFixture("v3.1.0")
	second, archive := bundle(t)
	s := openPairFixture(t, path, agent)
	installRelease(t, s, second, archive, ManualUpdates)
	requireSelected(t, s, second, &first)
}

func TestFollowLeavesAPendingPairToItsOwner(t *testing.T) {
	ctx := context.Background()
	path := filepath.Join(t.TempDir(), "store")
	agent, bundle := followFixture("v3.0.0")
	first, archive := bundle(t)
	installRelease(t, openPairFixture(t, path, agent), first, archive, AutomaticUpdates)
	agent, bundle = followFixture("v3.1.0")
	second, archive := bundle(t)
	s := openPairFixture(t, path, agent)
	preparePairFixture(t, s, second, archive)
	_, err := s.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
	require.ErrorIs(t, err, ErrPairPending)
	require.NoError(t, s.ActivatePair(ctx))
	candidate, err := s.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
	require.NoError(t, err)
	require.Nil(t, candidate, "after a paired update there is nothing to follow")
	requireSelected(t, s, second, &first)
}

// The installers of version 2 are gone when nd-manager has replaced both Agents of an interrupted update.
func TestAbandonedPairDoesNotBlockALaterAgent(t *testing.T) {
	ctx := context.Background()
	for name, operation := range map[string]ReleaseInstallOptions{
		"follow":    followRelease,
		"install":   {Operation: InstallRelease, Updates: AutomaticUpdates},
		"repair":    {Operation: RepairRelease, Updates: AutomaticUpdates},
		"uninstall": {},
	} {
		t.Run(name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "store")
			agent, bundle := followFixture("v2.13.0")
			first, archive := bundle(t)
			before := openPairFixture(t, path, agent)
			installRelease(t, before, first, archive, AutomaticUpdates)
			agent, bundle = followFixture("v2.13.1")
			second, archive := bundle(t)
			preparePairFixture(t, openPairFixture(t, path, agent), second, archive)
			_, err := before.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
			require.ErrorIs(t, err, ErrPairPending, "the owner can still activate it or roll it back")

			agent, bundle = followFixture("v3.0.0")
			third, archive := bundle(t)
			s := openPairFixture(t, path, agent)
			if operation.Operation == "" {
				require.NoError(t, s.Uninstall(ctx))
				return
			}
			candidate, err := s.BeginPublishedInstall(ctx, operation, fixtureLoader(t, third))
			require.NoError(t, err)
			require.NoError(t, candidate.Import(ctx, archive))
			require.NoError(t, candidate.Select())
			require.NoError(t, candidate.Close())
			requireSelected(t, s, third, &first)
		})
	}
}

func TestInterruptedReturnKeepsTheRuntimeOfTheEarlierAgent(t *testing.T) {
	ctx := context.Background()
	path := filepath.Join(t.TempDir(), "store")
	earlier, bundle := followFixture("v3.0.0")
	first, archive := bundle(t)
	installRelease(t, openPairFixture(t, path, earlier), first, archive, AutomaticUpdates)
	agent, bundle := followFixture("v3.1.0")
	second, archive := bundle(t)
	installRelease(t, openPairFixture(t, path, agent), second, archive, AutomaticUpdates)

	back := openPairFixture(t, path, earlier)
	candidate, err := back.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
	require.NoError(t, err)
	require.NoError(t, candidate.Download(ctx))
	sync, calls := back.syncSelection, 0
	back.syncSelection = func() error {
		// The first call precedes the selection; the second follows its write.
		if calls++; calls == 2 {
			return errors.New("interrupted")
		}
		return sync()
	}
	require.ErrorContains(t, candidate.Select(), "interrupted")
	require.NoError(t, candidate.Close())
	back.syncSelection = sync

	require.NoError(t, back.Sweep())
	candidate, err = back.BeginPublishedInstall(ctx, followRelease, noDiscovery(t))
	require.NoError(t, err)
	require.Nil(t, candidate)
	requireSelected(t, back, first, &first)
	consumer, err := back.AcquireSelected()
	require.NoError(t, err)
	require.NoError(t, consumer.Close())
}

func TestFailedFollowKeepsTheSelection(t *testing.T) {
	ctx := context.Background()
	path := filepath.Join(t.TempDir(), "store")
	agent, bundle := followFixture("v3.0.0")
	first, archive := bundle(t)
	installRelease(t, openPairFixture(t, path, agent), first, archive, AutomaticUpdates)
	agent, bundle = followFixture("v3.1.0")
	second, archive := bundle(t)
	s := openPairFixture(t, path, agent)
	begin := func() *Candidate {
		candidate, err := s.BeginPublishedInstall(ctx, followRelease, fixtureLoader(t, second))
		require.NoError(t, err)
		return candidate
	}
	limit := s.config.MaxBytes
	s.config.MaxBytes = 1
	candidate := begin()
	require.ErrorIs(t, candidate.Import(ctx, archive), ErrAllowance)
	require.NoError(t, candidate.Close())
	s.config.MaxBytes = limit
	requireSelected(t, s, first, nil)

	s.freeBytes = func(string) (int64, error) { return second.Manifest.Archive.ExpandedBytes, nil }
	candidate = begin()
	require.ErrorIs(t, candidate.Import(ctx, archive), ErrDiskSpace, "the archive needs space too")
	require.NoError(t, candidate.Close())
	s.freeBytes = freeBytes
	requireSelected(t, s, first, nil)

	candidate = begin()
	require.Error(t, candidate.Import(ctx, archiveFile(t, []byte("half an archive"))))
	require.NoError(t, candidate.Close())
	requireSelected(t, s, first, nil)
	staging, err := os.ReadDir(filepath.Join(path, "staging"))
	require.NoError(t, err)
	require.Empty(t, staging)

	// Interrupted between the recovery point and the selection.
	candidate = begin()
	require.NoError(t, candidate.Import(ctx, archive))
	require.NoError(t, s.withLock(func() error {
		return s.savePairRecovery(pairRecovery{Format: 1, Previous: candidate.replaced})
	}))
	require.NoError(t, candidate.Close())
	requireSelected(t, s, first, &first)
	consumer, err := s.AcquireSelected()
	require.NoError(t, err)
	require.NoError(t, consumer.Close())

	candidate = begin()
	require.NoError(t, candidate.Import(ctx, "/must-not-open"), "the prepared generation is used again")
	require.NoError(t, candidate.Select())
	require.NoError(t, candidate.Close())
	requireSelected(t, s, second, &first)
}

func TestFollowWaitsForAnotherProcess(t *testing.T) {
	ctx := context.Background()
	path := filepath.Join(t.TempDir(), "store")
	agent, bundle := followFixture("v3.0.0")
	first, archive := bundle(t)
	installRelease(t, openPairFixture(t, path, agent), first, archive, AutomaticUpdates)
	agent, bundle = followFixture("v3.1.0")
	second, archive := bundle(t)
	s, other := openPairFixture(t, path, agent), openPairFixture(t, path, agent)
	candidate, err := s.BeginPublishedInstall(ctx, followRelease, fixtureLoader(t, second))
	require.NoError(t, err)
	type result struct {
		candidate *Candidate
		err       error
	}
	done := make(chan result, 1)
	discovery := noDiscovery(t)
	go func() {
		candidate, err := other.BeginPublishedInstall(ctx, followRelease, discovery)
		done <- result{candidate, err}
	}()
	select {
	case <-done:
		t.Fatal("two processes prepare at the same time")
	case <-time.After(100 * time.Millisecond):
	}
	require.NoError(t, candidate.Import(ctx, archive))
	require.NoError(t, candidate.Select())
	require.NoError(t, candidate.Close())
	require.Equal(t, result{}, <-done, "the other process has nothing left to do")
}

const followHelperStore = "DEM_FOLLOW_HELPER_STORE"

// The parent kills this process in the middle of its download.
func TestFollowHelperProcess(t *testing.T) {
	path := os.Getenv(followHelperStore)
	if path == "" {
		return
	}
	agent, bundle := followFixture("v3.1.0")
	release, _ := bundle(t)
	s := openPairFixture(t, path, agent)
	candidate, err := s.BeginPublishedInstall(context.Background(), followRelease, fixtureLoader(t, release))
	require.NoError(t, err)
	_ = s.prepare(context.Background(), candidate.Manifest(), func() (io.ReadCloser, error) {
		return io.NopCloser(readFunc(func([]byte) (int, error) {
			fmt.Println("downloading")
			select {}
		})), nil
	})
}

func TestFollowAfterAKilledDownload(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	path := filepath.Join(t.TempDir(), "store")
	agent, bundle := followFixture("v3.0.0")
	first, archive := bundle(t)
	installRelease(t, openPairFixture(t, path, agent), first, archive, AutomaticUpdates)

	helper := helperCommand(ctx, "TestFollowHelperProcess", followHelperStore+"="+path)
	output, err := helper.StdoutPipe()
	require.NoError(t, err)
	require.NoError(t, helper.Start())
	_, err = io.ReadFull(output, make([]byte, len("downloading")))
	require.NoError(t, err)
	require.NoError(t, helper.Process.Kill())
	require.Error(t, helper.Wait())
	staging := filepath.Join(path, "staging")
	left, err := os.ReadDir(staging)
	require.NoError(t, err)
	require.Len(t, left, 1)

	agent, bundle = followFixture("v3.1.0")
	second, archive := bundle(t)
	s := openPairFixture(t, path, agent)
	requireSelected(t, s, first, nil)
	candidate, err := s.BeginPublishedInstall(ctx, followRelease, fixtureLoader(t, second))
	require.NoError(t, err)
	require.NoError(t, candidate.Import(ctx, archive))
	require.NoError(t, candidate.Select())
	require.NoError(t, candidate.Close())
	requireSelected(t, s, second, &first)
	left, err = os.ReadDir(staging)
	require.NoError(t, err)
	require.Empty(t, left)
}
