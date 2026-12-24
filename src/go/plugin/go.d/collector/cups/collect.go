// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"context"
	"errors"
	"fmt"
	"time"
)

// serverState is what one CUPS server told about its destinations and active jobs.
type serverState struct {
	destinations destinationCounts
	jobs         jobCounts
	// jobsByDestination has each configured destination, and each one that has jobs.
	jobsByDestination map[string]*jobCounts
	hasActiveJobs     bool
	hasTemporary      bool
}

// isBusy returns whether the state can change without another client.
func (s *serverState) isBusy() bool {
	// If the last job ends between the two requests, a destination still prints and there is no job.
	return s.hasActiveJobs || s.destinations.printing > 0 ||
		// cupsd deletes temporary queues when it exits, and else five minutes after their last job.
		s.hasTemporary
}

func (s *serverState) jobsOf(destination string) *jobCounts {
	counts, ok := s.jobsByDestination[destination]
	if !ok {
		counts = &jobCounts{}
		s.jobsByDestination[destination] = counts
	}
	return counts
}

// currentState asks the server, unless that would keep it awake or start it for nothing.
func (c *Collector) currentState(ctx context.Context) (*serverState, error) {
	if c.last != nil {
		switch c.idle.next(time.Now()) {
		case holdAnswer:
			return c.last, nil
		case reportEnd:
			return nil, errSchedulerEnded
		}
	}
	c.last = nil

	state, server, err := c.askServer(ctx)
	if err != nil {
		return nil, err
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	c.limitCharts(state)
	c.last = state

	socketPath := server.socketPath
	if socketPath != "" && !c.isDefaultSocket(socketPath) {
		socketPath = ""
	}
	c.idle.answered(time.Now(), socketPath, state.isBusy())
	return state, nil
}

// askServer finds the server first if there was no answer before.
func (c *Collector) askServer(ctx context.Context) (*serverState, *client, error) {
	if c.client != nil {
		server := c.client
		state, err := queryServer(ctx, server)
		if err != nil {
			err = fmt.Errorf("%s: %w", server.address, err)
			c.client = nil
		}
		return state, server, err
	}

	var errs []error
	for _, rawURL := range c.serverURLs() {
		server, err := newClient(ctx, rawURL, c.Config)
		if err != nil {
			return nil, nil, err
		}
		state, err := queryServer(ctx, server)
		if err != nil {
			errs = append(errs, fmt.Errorf("%s: %w", server.address, err))
			continue
		}
		// Without a configured address, one on the network is for this cycle only. The socket can come back, and a cupsd
		// that gets requests on the network does not exit when idle.
		if c.URL != "" || server.socketPath != "" {
			c.client = server
		}
		return state, server, nil
	}
	return nil, nil, errors.Join(errs...)
}

func queryServer(ctx context.Context, c *client) (*serverState, error) {
	// cupsd counts open connections as clients.
	defer c.close()

	state := &serverState{
		jobsByDestination: make(map[string]*jobCounts),
	}
	if err := queryDestinations(ctx, c, state); err != nil {
		return nil, err
	}
	if err := queryJobs(ctx, c, state); err != nil {
		return nil, err
	}
	return state, nil
}

func newRequest(operation uint16, requestedAttributes ...string) ippRequest {
	return ippRequest{
		operation: operation,
		attributes: []ippRequestAttribute{
			{
				tag:    ippTagName,
				name:   "requesting-user-name",
				values: []string{"netdata"},
			},
			{
				tag:    ippTagKeyword,
				name:   "requested-attributes",
				values: requestedAttributes,
			},
		},
	}
}
