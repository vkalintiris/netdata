// SPDX-License-Identifier: GPL-3.0-or-later

package netlistensd

import (
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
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
