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
	if c.last != nil && c.idle.answerHolds(time.Now()) {
		return c.last, nil
	}
	c.last = nil

	state, err := c.askServer(ctx)
	if err != nil {
		return nil, err
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	c.last = state
	if state.hasActiveJobs {
		c.idle.isBusy()
	} else {
		c.idle.answered(time.Now(), c.client.socketPath)
	}
	return state, nil
}

// askServer finds the server first if there was no answer before.
func (c *Collector) askServer(ctx context.Context) (*serverState, error) {
	if c.client != nil {
		state, err := queryServer(ctx, c.client)
		if err != nil {
			err = fmt.Errorf("%s: %w", c.client.address, err)
			c.client = nil
		}
		return state, err
	}

	var errs []error
	for _, rawURL := range c.serverURLs() {
		client, err := newClient(ctx, rawURL, c.Config)
		if err != nil {
			return nil, err
		}
		state, err := queryServer(ctx, client)
		if err == nil {
			c.client = client
			return state, nil
		}
		errs = append(errs, fmt.Errorf("%s: %w", client.address, err))
	}
	return nil, errors.Join(errs...)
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
