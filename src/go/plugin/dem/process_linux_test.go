// SPDX-License-Identifier: GPL-3.0-or-later

package dem

import (
	"bytes"
	"context"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/netdata/netdata/go/plugins/internal/browserruntimetest"
	"github.com/netdata/netdata/go/plugins/internal/pgptest"
	"github.com/netdata/netdata/go/plugins/pkg/buildinfo"
	"github.com/netdata/netdata/go/plugins/plugin/dem/synthetic/browserruntime"
	"github.com/stretchr/testify/require"
)

type transportFunc func(*http.Request) (*http.Response, error)

func (f transportFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

// installOldRuntime installs the runtime of an earlier Agent with an older
// execution contract, so that an update does not wait.
func installOldRuntime(t *testing.T, path string) {
	t.Helper()
	agent := browserruntime.AgentRelease{Version: "v3.0.0", Channel: "stable", Source: strings.Repeat("a", 40)}
	b := browserruntimetest.NewBundle(t, "old", browserruntimetest.Entry{
		Name: "release-info", Mode: 0644,
		Contents: []byte("version=" + agent.Version + "\nchannel=" + agent.Channel + "\nsource=" + agent.Source + "\n"),
	})
	manifest := browserruntime.Manifest{
		Format: 1, Contract: 2, Version: agent.Version, Platform: "linux/" + runtime.GOARCH,
		Archive: browserruntime.Archive(b.Bounds), Layout: browserruntime.Layout(b.Layout),
	}
	manifest.Archive.URL = "https://artifacts.example.invalid/runtime.tar.zst"
	for _, binding := range b.Bindings {
		manifest.Bindings = append(manifest.Bindings, browserruntime.Binding(binding))
	}
	key := pgptest.Key(t, 66)
	trust, err := browserruntime.ParseReleaseKeyring(pgptest.Public(t, key))
	require.NoError(t, err)
	envelope, err := pgptest.Release(browserruntime.Release{
		Format: 2, Agent: &agent, Manifest: manifest,
		Sources: browserruntime.ReleaseSource{URL: manifest.Archive.URL, SHA256: strings.Repeat("b", 64), Bytes: 1},
	}, key)
	require.NoError(t, err)
	verified, err := browserruntime.VerifyRelease(envelope, trust)
	require.NoError(t, err)

	config := browserruntime.DefaultConfig(path)
	config.Agent = &agent
	store, err := browserruntime.Open(config)
	require.NoError(t, err)
	candidate, err := store.BeginPublishedInstall(t.Context(), browserruntime.ReleaseInstallOptions{
		Operation: browserruntime.InstallRelease,
		Updates:   browserruntime.AutomaticUpdates,
	}, func(context.Context) (browserruntime.VerifiedRelease, error) { return verified, nil })
	require.NoError(t, err)
	archive := filepath.Join(t.TempDir(), "archive.tar.zst")
	require.NoError(t, os.WriteFile(archive, b.Data, 0600))
	require.NoError(t, candidate.Import(t.Context(), archive))
	require.NoError(t, candidate.Select())
	require.NoError(t, candidate.Close())
	require.NoError(t, store.Close())
	for _, name := range []string{
		"selection.json", filepath.Join("generations", manifest.Archive.SHA256, "prepared.json"),
	} {
		name = filepath.Join(path, name)
		data, err := os.ReadFile(name)
		require.NoError(t, err)
		data = bytes.Replace(data, []byte(`"contract":2`), []byte(`"contract":1`), 1)
		require.NoError(t, os.WriteFile(name, data, 0600))
	}
}

func TestOnlyThePluginOfAnAgentUpdatesTheRuntime(t *testing.T) {
	version, channel, ref := buildinfo.ReleaseVersion, buildinfo.ReleaseChannel, buildinfo.ReleaseRef
	buildinfo.ReleaseVersion, buildinfo.ReleaseChannel, buildinfo.ReleaseRef = "v3.1.0", "stable", strings.Repeat("c", 40)
	requests := make(chan string, 1)
	previous := http.DefaultTransport
	http.DefaultTransport = transportFunc(func(r *http.Request) (*http.Response, error) {
		requests <- r.URL.String()
		return nil, errors.New("no network")
	})
	t.Cleanup(func() {
		http.DefaultTransport = previous
		buildinfo.ReleaseVersion, buildinfo.ReleaseChannel, buildinfo.ReleaseRef = version, channel, ref
	})
	for name, private := range map[string]bool{"plugin of an Agent": false, "run in a terminal": true} {
		t.Run(name, func(t *testing.T) {
			cfg := processConfig(t)
			installOldRuntime(t, cfg.Runtime.CachePath)
			process, err := Open(Options{Config: cfg, VarLibDir: t.TempDir(), Private: private})
			require.NoError(t, err)
			go process.runtime.Host.Run(t.Context())
			var got string
			select {
			case got = <-requests:
			case <-time.After(map[bool]time.Duration{false: 10 * time.Second, true: 300 * time.Millisecond}[private]):
			}
			if private {
				require.Empty(t, got)
			} else {
				require.Equal(t, browserruntime.ReleaseKeyringURL, got)
			}
			require.NoError(t, process.Close())
		})
	}
}
