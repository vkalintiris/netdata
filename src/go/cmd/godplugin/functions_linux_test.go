// SPDX-License-Identifier: GPL-3.0-or-later

package main

import (
	"testing"

	"github.com/netdata/netdata/go/plugins/plugin/go.d/collector/systemdunits/unitsfunc"

	"github.com/stretchr/testify/assert"
)

func TestProcessFunctions(t *testing.T) {
	assert.Empty(t, processFunctions("postgres"))
	for _, module := range []string{"", "all"} {
		assert.Len(t, processFunctions(module), len(unitsfunc.Providers()))
	}
}
