// SPDX-License-Identifier: GPL-3.0-or-later

package cups

import (
	"context"
	"errors"
	"fmt"
)

// The values of printer-state (RFC 8011, section 5.4.11).
const (
	printerIdle       int32 = 3
	printerProcessing int32 = 4
	printerStopped    int32 = 5
)

type destinationCounts struct {
	idle     int
	printing int
	stopped  int

	total     int
	accepting int
	shared    int
}

// queryDestinations adds the printers and classes of the server to the state.
func queryDestinations(ctx context.Context, c *client, state *serverState) error {
	reader := destinationReader{
		state: state,
	}
	err := c.do(ctx, newRequest(ippOpCupsGetPrinters,
		"printer-name",
		"printer-uri-supported",
		"printer-is-accepting-jobs",
		"printer-is-shared",
		"printer-is-temporary",
		"printer-state",
	), &reader)
	if status, ok := errors.AsType[ippStatusError](err); ok && uint16(status) == ippStatusNotFound {
		return nil // The server has no destinations.
	}
	if err != nil {
		return fmt.Errorf("get the printers: %w", err)
	}
	reader.finish()
	return nil
}

type destination struct {
	name        string
	hasURI      bool
	isAccepting bool
	isShared    bool
	isTemporary bool
	state       int32
}

type destinationReader struct {
	state   *serverState
	current destination
}

func (r *destinationReader) startGroup(byte) { r.finish() }

func (r *destinationReader) attribute(attr ippAttribute) {
	switch string(attr.name) {
	case "printer-name":
		r.current.name = attr.text(ippTagName)
	case "printer-uri-supported":
		r.current.hasURI = attr.text(ippTagURI) != ""
	case "printer-is-accepting-jobs":
		r.current.isAccepting = attr.boolean()
	case "printer-is-shared":
		r.current.isShared = attr.boolean()
	case "printer-is-temporary":
		r.current.isTemporary = attr.boolean()
	case "printer-state":
		r.current.state = attr.integer(ippTagEnum)
	}
}

// finish counts the current destination. A group without a name and a URI is not a configured queue.
func (r *destinationReader) finish() {
	dest := r.current
	r.current = destination{}
	if dest.name == "" || !dest.hasURI {
		return
	}

	counts := &r.state.destinations
	counts.total++
	if dest.isAccepting {
		counts.accepting++
	}
	if dest.isShared {
		counts.shared++
	}
	switch dest.state {
	case printerIdle:
		counts.idle++
	case printerProcessing:
		counts.printing++
	case printerStopped:
		counts.stopped++
	}
	r.state.hasTemporary = r.state.hasTemporary || dest.isTemporary
	r.state.jobsOf(dest.name) // A destination without jobs has charts too.
}
