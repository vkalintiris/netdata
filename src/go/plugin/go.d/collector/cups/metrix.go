// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import "github.com/netdata/netdata/go/plugins/pkg/metrix"

const destinationLabel = "destination"

type metrics struct {
	meter        metrix.SnapshotMeter
	destinations destinationMetrics
	jobs         jobMetrics
}

func newMetrics(store metrix.CollectorStore) metrics {
	meter := store.Write().SnapshotMeter("")
	return metrics{
		meter:        meter,
		destinations: newDestinationMetrics(meter),
		jobs:         newJobMetrics(meter, "jobs"),
	}
}

type destinationMetrics struct {
	idle     metrix.SnapshotGauge
	printing metrix.SnapshotGauge
	stopped  metrix.SnapshotGauge

	total     metrix.SnapshotGauge
	accepting metrix.SnapshotGauge
	shared    metrix.SnapshotGauge
}

func newDestinationMetrics(meter metrix.SnapshotMeter) destinationMetrics {
	return destinationMetrics{
		idle:      meter.Gauge("destinations_idle"),
		printing:  meter.Gauge("destinations_printing"),
		stopped:   meter.Gauge("destinations_stopped"),
		total:     meter.Gauge("destinations_total"),
		accepting: meter.Gauge("destinations_accepting_jobs"),
		shared:    meter.Gauge("destinations_shared"),
	}
}

type jobMetrics struct {
	pending    jobGroupMetrics
	held       jobGroupMetrics
	processing jobGroupMetrics
}

type jobGroupMetrics struct {
	number    metrix.SnapshotGauge
	kilobytes metrix.SnapshotGauge
}

func newJobMetrics(meter metrix.SnapshotMeter, prefix string) jobMetrics {
	group := func(state string) jobGroupMetrics {
		return jobGroupMetrics{
			number:    meter.Gauge(prefix + "_" + state),
			kilobytes: meter.Gauge(prefix + "_" + state + "_kilobytes"),
		}
	}
	return jobMetrics{
		pending:    group("pending"),
		held:       group("held"),
		processing: group("processing"),
	}
}
