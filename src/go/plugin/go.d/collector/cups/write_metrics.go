// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import "github.com/netdata/netdata/go/plugins/pkg/metrix"

func (m *metrics) write(state *serverState) {
	m.destinations.write(state.destinations)
	m.jobs.write(state.jobs)
	for name, counts := range state.jobsByDestination {
		meter := m.meter.WithLabels(metrix.Label{
			Key:   destinationLabel,
			Value: name,
		})
		jobs := newJobMetrics(meter, "destination_jobs")
		jobs.write(*counts)
	}
}

func (m *destinationMetrics) write(counts destinationCounts) {
	m.idle.Observe(float64(counts.idle))
	m.printing.Observe(float64(counts.printing))
	m.stopped.Observe(float64(counts.stopped))

	m.total.Observe(float64(counts.total))
	m.accepting.Observe(float64(counts.accepting))
	m.shared.Observe(float64(counts.shared))
}

func (m *jobMetrics) write(counts jobCounts) {
	m.pending.write(counts.pending)
	m.held.write(counts.held)
	m.processing.write(counts.processing)
}

func (m *jobGroupMetrics) write(group jobGroup) {
	m.number.Observe(float64(group.number))
	m.kilobytes.Observe(float64(group.kilobytes))
}
