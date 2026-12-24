// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"os"
	"slices"
	"strconv"

	"github.com/godbus/dbus/v5"
)

const (
	busAddressEnv    = "DBUS_SYSTEM_BUS_ADDRESS"
	defaultBusSocket = "/run/dbus/system_bus_socket"

	systemdService = "org.freedesktop.systemd1"
	systemdPath    = "/org/freedesktop/systemd1"
	listUnits      = "org.freedesktop.systemd1.Manager.ListUnits"
	getProperty    = "org.freedesktop.DBus.Properties.Get"

	unitInterface = "org.freedesktop.systemd1.Unit"

	// Many calls at a time save round trips, which are slow while systemd is busy. dbus-daemon allows 128 calls without
	// a reply for one connection.
	maxCallsInFlight = 32
)

// typeInterfaces has the interfaces with the property Result. The other types of units do not have it.
var typeInterfaces = map[string]string{
	"service":   "org.freedesktop.systemd1.Service",
	"socket":    "org.freedesktop.systemd1.Socket",
	"mount":     "org.freedesktop.systemd1.Mount",
	"automount": "org.freedesktop.systemd1.Automount",
	"swap":      "org.freedesktop.systemd1.Swap",
	"timer":     "org.freedesktop.systemd1.Timer",
	"path":      "org.freedesktop.systemd1.Path",
	"scope":     "org.freedesktop.systemd1.Scope",
}

// listedUnit is one unit in the reply to ListUnits. The order of the fields is that of the D-Bus signature.
type listedUnit struct {
	ID          string
	Description string
	LoadState   string
	ActiveState string
	SubState    string
	Following   string
	Path        dbus.ObjectPath
	JobID       uint32
	JobType     string
	JobPath     dbus.ObjectPath
}

type unitProperties struct {
	Type           string
	Result         string
	UnitFileState  string
	UnitFilePreset string
	FreezerState   string
}

type client struct {
	conn *dbus.Conn
}

// connectToSystemd opens a connection to the system bus, which is closed at the latest when ctx ends.
func connectToSystemd(ctx context.Context) (systemdConn, error) {
	conn, err := dbus.Connect(
		cmp.Or(os.Getenv(busAddressEnv), "unix:path="+defaultBusSocket),
		dbus.WithContext(ctx),
		dbus.WithAuth(dbus.AuthExternal(strconv.Itoa(os.Getuid()))),
	)
	if err != nil {
		return nil, fmt.Errorf("cannot connect to the D-Bus system bus: %w", err)
	}
	return &client{conn: conn}, nil
}

func (c *client) Close() { _ = c.conn.Close() }

func (c *client) ListUnits(ctx context.Context) ([]listedUnit, error) {
	var units []listedUnit
	if err := c.call(ctx, systemdPath, listUnits).Store(&units); err != nil {
		return nil, fmt.Errorf("systemd does not list its units: %w", err)
	}
	return units, nil
}

type propertyCall struct {
	unitID string
	value  *string
	call   *dbus.Call
}

// UnitProperties returns the properties of each unit. It leaves a property empty if systemd refuses to return it: the
// unit is gone, or this version of systemd does not have the property.
//
// It asks for each property on its own. GetAll takes one call, but systemd then collects hundreds of properties, which
// costs it many times more.
func (c *client) UnitProperties(ctx context.Context, units []listedUnit) ([]unitProperties, error) {
	props := make([]unitProperties, len(units))
	pending := make([]propertyCall, 0, maxCallsInFlight)
	receive := func() error {
		oldest := pending[0]
		pending = slices.Delete(pending, 0, 1)
		var value dbus.Variant
		if err := (<-oldest.call.Done).Store(&value); err != nil {
			if isUnitError(err) {
				return nil
			}
			return fmt.Errorf("systemd does not return the properties of %s: %w", oldest.unitID, err)
		}
		*oldest.value, _ = value.Value().(string)
		return nil
	}

	for i, unit := range units {
		object := c.conn.Object(systemdService, unit.Path)
		for _, p := range propertiesOf(unitType(unit.ID), &props[i]) {
			if len(pending) == maxCallsInFlight {
				if err := receive(); err != nil {
					return nil, err
				}
			}
			call := object.GoWithContext(ctx, getProperty, dbus.FlagNoAutoStart, make(chan *dbus.Call, 1), p.iface, p.name)
			pending = append(pending, propertyCall{unitID: unit.ID, value: p.value, call: call})
		}
	}
	for len(pending) > 0 {
		if err := receive(); err != nil {
			return nil, err
		}
	}
	return props, nil
}

type property struct {
	iface, name string
	value       *string
}

// propertiesOf returns the properties that units of this type have, and where to store them.
func propertiesOf(typ string, props *unitProperties) []property {
	properties := []property{
		{unitInterface, "UnitFileState", &props.UnitFileState},
		{unitInterface, "UnitFilePreset", &props.UnitFilePreset},
		{unitInterface, "FreezerState", &props.FreezerState},
	}
	if iface, ok := typeInterfaces[typ]; ok {
		properties = append(properties, property{iface, "Result", &props.Result})
		if typ == "service" || typ == "mount" {
			properties = append(properties, property{iface, "Type", &props.Type})
		}
	}
	return properties
}

func (c *client) call(ctx context.Context, path dbus.ObjectPath, method string, args ...any) *dbus.Call {
	return c.conn.Object(systemdService, path).CallWithContext(ctx, method, dbus.FlagNoAutoStart, args...)
}

// isUnitError reports whether err is about one unit and not about systemd or the bus.
func isUnitError(err error) bool {
	dbusErr, ok := errors.AsType[dbus.Error](err)
	if !ok {
		return false
	}
	switch dbusErr.Name {
	case "org.freedesktop.DBus.Error.ServiceUnknown",
		"org.freedesktop.DBus.Error.NameHasNoOwner",
		"org.freedesktop.DBus.Error.NoReply",
		"org.freedesktop.DBus.Error.Disconnected",
		"org.freedesktop.DBus.Error.LimitsExceeded":
		return false
	}
	return true
}
