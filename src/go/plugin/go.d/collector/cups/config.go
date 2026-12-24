// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"time"

	"github.com/netdata/netdata/go/plugins/pkg/confopt"
	"github.com/netdata/netdata/go/plugins/pkg/tlscfg"
)

// CUPS answers all clients in one thread, and jobs take seconds.
const defaultUpdateEvery = 10

type Config struct {
	Vnode              string           `yaml:"vnode,omitempty"               json:"vnode"`
	UpdateEvery        int              `yaml:"update_every,omitempty"        json:"update_every"`
	AutoDetectionRetry int              `yaml:"autodetection_retry,omitempty" json:"autodetection_retry"`
	URL                string           `yaml:"url,omitempty"                 json:"url"`
	Timeout            confopt.Duration `yaml:"timeout,omitempty"             json:"timeout"`
	tlscfg.TLSConfig   `yaml:",inline" json:""`
}

func defaultConfig() Config {
	return Config{
		// A server that systemd starts for the request has to read its configuration first.
		Timeout: confopt.Duration(5 * time.Second),
	}
}
