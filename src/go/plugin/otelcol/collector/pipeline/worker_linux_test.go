// SPDX-License-Identifier: GPL-3.0-or-later

package pipeline

import (
	"context"
	"os"
	"path/filepath"
	"testing"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/ndexec"
)

const workerScript = `#!/bin/sh
[ "$2" = /pipelines/a.yaml ] || exit 3
case "$1" in
managed-validate) exit 0 ;;
managed) echo READY; read ignored; echo flushed > "$0.flushed" ;;
esac
`

func TestWorkerThroughManager(t *testing.T) {
	ndmanagertest.CheckLeaks(t)
	dir := t.TempDir()
	worker := filepath.Join(dir, "netdata-otelcol")
	require.NoError(t, os.WriteFile(worker, []byte(workerScript), 0o755))
	// Through nd-run, the worker would run without its privileges.
	t.Cleanup(ndexec.SetRunnerPathsForTests(filepath.Join(dir, "missing-nd-run"), ""))
	fake, client := ndmanagertest.New(t, "netdata-otelcol")
	t.Cleanup(ndexec.SetManagerForTests(client))
	fake.Serve(map[string]string{"netdata-otelcol": worker})
	c := &Collector{
		worker: worker,
		path:   "/pipelines/a.yaml",
	}

	require.NoError(t, c.Check(t.Context()))
	invalid := &Collector{
		worker: worker,
		path:   "/pipelines/b.yaml",
	}
	require.ErrorContains(t, invalid.Check(t.Context()), "exit status 3")

	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	require.ErrorIs(t, c.Run(ctx, cancel), context.Canceled)
	assert.FileExists(t, worker+".flushed", "the worker was not left to shut down by itself")

	fake.Die()
	require.ErrorIs(t, c.Check(t.Context()), ndmanager.ErrGone)
	require.ErrorIs(t, c.Run(t.Context(), func() {}), ndmanager.ErrGone)
}
