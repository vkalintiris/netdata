// SPDX-License-Identifier: GPL-3.0-or-later

package main

import (
	"github.com/netdata/netdata/go/plugins/pkg/funcapi"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/collector/systemdunits/unitsfunc"
)

// processFunctions returns none for the run of a single module, which has to end if there is no such module.
func processFunctions(module string) []funcapi.ProcessFunctionProvider {
	if module != "" && module != "all" {
		return nil
	}
	return unitsfunc.Providers()
}
