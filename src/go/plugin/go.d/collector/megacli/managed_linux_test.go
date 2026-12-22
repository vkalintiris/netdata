// SPDX-License-Identifier: GPL-3.0-or-later

package megacli

import (
	"testing"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/ndexec"
)

// A start that nd-manager refuses says nothing about the BBUs.
func TestCollector_BBUQueryRefusedByManager(t *testing.T) {
	_, client := ndmanagertest.New(t, "ndsudo")
	t.Cleanup(ndexec.SetManagerForTests(client))
	cli := &fakeMegaCLI{
		adapters: dataAdapters,
		bbus:     dataBBURecent,
		bbusErr:  &ndmanager.RefusedError{Program: "ndsudo"},
	}
	c := newTestCollector(cli)
	require.NoError(t, collectCycle(t.Context(), t, c))
	assert.NotContains(t, deviceReadings(c)["0"], "bbu_charge")

	cli.bbusErr = nil
	require.NoError(t, collectCycle(t.Context(), t, c))
	assert.Equal(t, 71.0, deviceReadings(c)["0"]["bbu_charge"])
}
