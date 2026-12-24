// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"context"
	"errors"
	"slices"
	"time"

	"github.com/netdata/netdata/go/plugins/pkg/funcapi"
)

const (
	providerID = "systemd"
	methodID   = "list-units"
	// FunctionName is shared with the C implementation, systemd-units.plugin. See availability.
	FunctionName = "systemd-list-units"

	functionHelp = "View the status of systemd units"
	updateEvery  = 10

	statusClientClosed = 499
	statusTimeout      = 504
)

// systemdConn is the part of the D-Bus API of systemd that the Function uses.
type systemdConn interface {
	ListUnits(ctx context.Context) ([]listedUnit, error)
	UnitProperties(ctx context.Context, units []listedUnit) ([]unitProperties, error)
	Close()
}

// Providers declares the Function as one of the plugin process, so it is there without a collector job. Without systemd
// there is none, so that the plugin does not run only for a Function that it can never offer.
func Providers() []funcapi.ProcessFunctionProvider { return providers(newAvailability()) }

func providers(a availability) []funcapi.ProcessFunctionProvider {
	if !a.hasSystemd() {
		return nil
	}
	return []funcapi.ProcessFunctionProvider{newProvider(a)}
}

func newProvider(a availability) funcapi.ProcessFunctionProvider {
	return funcapi.ProcessFunctionProvider{
		ID:         providerID,
		Functions:  func() []funcapi.FunctionConfig { return declarations(a) },
		NewHandler: func() funcapi.MethodHandler { return newHandler() },
	}
}

func declarations(a availability) []funcapi.FunctionConfig {
	return []funcapi.FunctionConfig{{
		ID:           methodID,
		FunctionName: FunctionName,
		Name:         "Systemd Units",
		Help:         functionHelp,
		UpdateEvery:  updateEvery,
		ResponseType: "table",
		RequireCloud: true,
		Available:    a.available,
		// The response, info included, is the one of the C implementation, which has no selectors.
		RawRequest: true,
	}}
}

type handler struct {
	connect func(ctx context.Context) (systemdConn, error)
	now     func() time.Time
}

func newHandler() *handler {
	return &handler{
		connect: connectToSystemd,
		now:     time.Now,
	}
}

func (*handler) MethodParams(context.Context, string) ([]funcapi.ParamConfig, error) { return nil, nil }

func (*handler) Cleanup(context.Context) {}

func (h *handler) Handle(ctx context.Context, method string, _ funcapi.ResolvedParams) *funcapi.FunctionResponse {
	return h.HandleRaw(ctx, funcapi.RawMethodRequest{Method: method})
}

func (h *handler) HandleRaw(ctx context.Context, req funcapi.RawMethodRequest) *funcapi.FunctionResponse {
	if req.Method != methodID {
		return funcapi.NotFoundResponse(req.Method)
	}
	if req.Info || slices.Contains(req.Args, "help") {
		return funcapi.RawResponse(infoResponse())
	}

	units, err := h.queryUnits(ctx)
	switch {
	case errors.Is(ctx.Err(), context.DeadlineExceeded):
		return funcapi.ErrorResponse(statusTimeout, "timed out while reading the units from systemd")
	case ctx.Err() != nil:
		return funcapi.ErrorResponse(statusClientClosed, "the request was cancelled")
	case err != nil:
		return funcapi.UnavailableResponse(err.Error())
	}
	assignPriorities(units)
	return funcapi.RawResponse(tableResponse(units, h.now()))
}
