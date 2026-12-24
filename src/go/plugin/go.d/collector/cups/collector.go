// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"context"
	_ "embed"

	"github.com/netdata/netdata/go/plugins/pkg/metrix"
	"github.com/netdata/netdata/go/plugins/plugin/framework/collectorapi"
)

//go:embed "config_schema.json"
var configSchema string

//go:embed "charts.yaml"
var chartTemplateYAML string

func init() {
	collectorapi.Register("cups", collectorapi.Creator{
		JobConfigSchema: configSchema,
		Defaults: collectorapi.Defaults{
			UpdateEvery: defaultUpdateEvery,
		},
		CreateV2: func() collectorapi.CollectorV2 { return New() },
		Config:   func() any { return &Config{} },
	})
}

func New() *Collector {
	store := metrix.NewCollectorStore()
	return &Collector{
		Config:     defaultConfig(),
		store:      store,
		metrics:    newMetrics(store),
		sockets:    defaultSockets,
		networkURL: defaultNetworkURL,
		idle: idleServer{
			find:        func(lastPID int) []scheduler { return findSchedulers("/proc", lastPID) },
			isListening: func(path string) bool { return isListening("/proc", path) },
		},
	}
}

type Collector struct {
	collectorapi.Base
	Config `yaml:",inline" json:""`

	store   metrix.CollectorStore
	metrics metrics

	sockets    []string
	networkURL string
	client     *client // nil until a server gives an answer, and after an error
	last       *serverState
	idle       idleServer

	charted     map[string]*jobCounts // The destinations that had charts in the last answer.
	warnedLimit bool
}

func (c *Collector) Configuration() any { return c.Config }

func (c *Collector) Init(ctx context.Context) error {
	if err := c.checkOtherPlugin(); err != nil {
		return err
	}
	if c.URL == "" {
		return nil
	}
	client, err := newClient(ctx, c.URL, c.Config)
	if err != nil {
		return err
	}
	c.client = client
	return nil
}

func (c *Collector) Check(ctx context.Context) error {
	_, err := c.currentState(ctx)
	return err
}

func (c *Collector) Collect(ctx context.Context) error {
	state, err := c.currentState(ctx)
	if err != nil {
		return err
	}
	c.metrics.write(state)
	return nil
}

func (c *Collector) Cleanup(context.Context) {}

func (c *Collector) MetricStore() metrix.CollectorStore { return c.store }

func (c *Collector) ChartTemplateYAML() string { return chartTemplateYAML }
