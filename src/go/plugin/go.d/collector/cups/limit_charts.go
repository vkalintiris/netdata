// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"cmp"
	"maps"
	"slices"
	"strings"
)

// maxDestinationCharts is the number of destinations that can have charts of their own. A broken or hostile server can
// send more than 100,000 in one answer.
const maxDestinationCharts = 1000

// limitCharts removes the destinations over the limit. Those that had charts keep them, and the others follow by name,
// so that the charts do not change from cycle to cycle.
func (c *Collector) limitCharts(state *serverState) {
	all := state.jobsByDestination
	if len(all) > maxDestinationCharts {
		rank := func(name string) int {
			if _, ok := c.charted[name]; ok {
				return 0
			}
			return 1
		}
		names := slices.SortedFunc(maps.Keys(all), func(a, b string) int {
			return cmp.Or(cmp.Compare(rank(a), rank(b)), strings.Compare(a, b))
		})
		state.jobsByDestination = make(map[string]*jobCounts, maxDestinationCharts)
		for _, name := range names[:maxDestinationCharts] {
			state.jobsByDestination[name] = all[name]
		}
		if !c.warnedLimit {
			c.warnedLimit = true
			c.Warningf("the CUPS server has %d printers and classes, and only %d of them get charts of their own",
				len(all), maxDestinationCharts)
		}
	}
	c.charted = state.jobsByDestination
}
