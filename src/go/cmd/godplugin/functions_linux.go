// SPDX-License-Identifier: GPL-3.0-or-later

package main

import (
	"github.com/netdata/netdata/go/plugins/pkg/funcapi"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/collector/systemdunits/unitsfunc"
)

func processFunctions() []funcapi.ProcessFunctionProvider {
	return []funcapi.ProcessFunctionProvider{unitsfunc.Provider()}
}
