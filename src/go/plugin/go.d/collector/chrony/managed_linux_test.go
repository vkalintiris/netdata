// SPDX-License-Identifier: GPL-3.0-or-later

package chrony

import (
	"testing"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"

	"github.com/netdata/netdata/go/plugins/pkg/metrix"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/ndexec"
)

// A start that nd-manager refuses says nothing about chronyc.
func TestCollector_ServerStatsRefusedByManager(t *testing.T) {
	_, client := ndmanagertest.New(t, "ndsudo")
	t.Cleanup(ndexec.SetManagerForTests(client))
	cmd := &mockChronyc{
		output: serverStatsOutput,
		err:    &ndmanager.RefusedError{Program: "ndsudo"},
	}
	c := newTestCollector(t, &mockClient{}, cmd)
	require.NoError(t, collectCycle(t.Context(), c))
	_, ok := c.store.Read().MeasureSet("packets", nil)
	assert.False(t, ok)

	cmd.err = nil
	require.NoError(t, collectCycle(t.Context(), c))
	assert.Equal(t, 45.0, readField(t, c.store.Read(metrix.ReadFlatten()), "packets", "ntp_received"))
}
