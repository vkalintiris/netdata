// SPDX-License-Identifier: GPL-3.0-or-later

package ethtool

import (
	"errors"
	"testing"

	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"

	"github.com/netdata/netdata/go/plugins/pkg/ndmanager"
	"github.com/netdata/netdata/go/plugins/pkg/ndmanager/ndmanagertest"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/ndexec"
)

// A start that nd-manager refuses says nothing about the module.
func TestCollector_RefusedByManager(t *testing.T) {
	_, client := ndmanagertest.New(t, "ndsudo")
	t.Cleanup(ndexec.SetManagerForTests(client))
	cli := &failingEthtool{err: &ndmanager.RefusedError{Program: "ndsudo"}}
	c := newTestCollector(t, "eth0", cli)
	require.ErrorContains(t, c.Check(t.Context()), "no interface reported DDM readings")

	cli.err = nil
	newPoller(t, c)()
	assert.Equal(t, map[string]map[string]float64{"eth0": {"voltage": 3000}}, readings(c))

	// Any other failure still disables the module.
	cli.err = errors.New("exit status 1")
	require.Error(t, c.Check(t.Context()))
	cli.err = nil
	require.Error(t, c.Check(t.Context()))
}

type failingEthtool struct{ err error }

func (e *failingEthtool) moduleEEPROM(string) ([]byte, error) {
	return []byte("Module voltage: 3 V"), e.err
}
