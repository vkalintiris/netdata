// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"context"
	"fmt"
	"net/url"
	"strings"
)

// The values of job-state (RFC 8011, section 5.3.7) of jobs that are not complete. CUPS also has stopped jobs among
// them, which the charts do not show.
const (
	jobPending    int32 = 3
	jobHeld       int32 = 4
	jobProcessing int32 = 5
)

type jobCounts struct {
	pending    jobGroup
	held       jobGroup
	processing jobGroup
}

type jobGroup struct {
	number    int
	kilobytes int64
}

func (c *jobCounts) add(state, kilobytes int32) {
	var group *jobGroup
	switch state {
	case jobPending:
		group = &c.pending
	case jobHeld:
		group = &c.held
	case jobProcessing:
		group = &c.processing
	default:
		return
	}
	group.number++
	group.kilobytes += int64(max(kilobytes, 0))
}

// queryJobs adds the jobs that are not complete to the state.
func queryJobs(ctx context.Context, c *client, state *serverState) error {
	request := newRequest(ippOpGetJobs,
		"job-id",
		"job-k-octets",
		"job-printer-uri",
		"job-state",
	)
	request.attributes = append([]ippRequestAttribute{{
		tag:    ippTagURI,
		name:   "printer-uri",
		values: []string{"ipp://localhost/"},
	}}, request.attributes...)

	reader := jobReader{
		state: state,
	}
	if err := c.do(ctx, request, &reader); err != nil {
		return fmt.Errorf("get the jobs: %w", err)
	}
	reader.finish()
	return nil
}

type job struct {
	id          int32
	kilobytes   int32
	destination string
	state       int32
}

type jobReader struct {
	state   *serverState
	current job
}

func (r *jobReader) startGroup(byte) {
	r.finish()
	// With JobPrivateValues, cupsd can hide job-state. Like libcups, the collector takes such a job as pending.
	r.current.state = jobPending
}

func (r *jobReader) attribute(attr ippAttribute) {
	switch string(attr.name) {
	case "job-id":
		r.current.id = attr.integer(ippTagInteger)
	case "job-k-octets":
		r.current.kilobytes = attr.integer(ippTagInteger)
	case "job-printer-uri":
		r.current.destination = destinationOfURI(attr.text(ippTagURI))
	case "job-state":
		r.current.state = attr.integer(ippTagEnum)
	}
}

func (r *jobReader) finish() {
	done := r.current
	r.current = job{}
	if done.id == 0 || done.destination == "" {
		return
	}
	r.state.hasActiveJobs = true
	r.state.jobs.add(done.state, done.kilobytes)
	r.state.jobsOf(done.destination).add(done.state, done.kilobytes)
}

// destinationOfURI returns the name at the end of a URI like ipp://localhost/printers/NAME.
func destinationOfURI(uri string) string {
	name := uri[strings.LastIndexByte(uri, '/')+1:]
	if decoded, err := url.PathUnescape(name); err == nil {
		return decoded
	}
	return name
}
