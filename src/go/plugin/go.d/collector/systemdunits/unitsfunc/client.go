// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"os"
	"strconv"

	"github.com/godbus/dbus/v5"
)

const (
	busAddressEnv    = "DBUS_SYSTEM_BUS_ADDRESS"
	defaultBusSocket = "/run/dbus/system_bus_socket"

	systemdService = "org.freedesktop.systemd1"
	systemdPath    = "/org/freedesktop/systemd1"
	listUnits      = "org.freedesktop.systemd1.Manager.ListUnits"
	getAll         = "org.freedesktop.DBus.Properties.GetAll"
)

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

// UnitProperties returns zero values for a unit that systemd refuses to describe, for example because it is gone.
func (c *client) UnitProperties(ctx context.Context, unit listedUnit) (unitProperties, error) {
	var props map[string]dbus.Variant
	// An empty interface name selects all interfaces of the unit, so one call is enough.
	if err := c.call(ctx, unit.Path, getAll, "").Store(&props); err != nil {
		if isUnitError(err) {
			return unitProperties{}, nil
		}
		return unitProperties{}, fmt.Errorf("systemd does not return the properties of %s: %w", unit.ID, err)
	}
	str := func(name string) string {
		s, _ := props[name].Value().(string)
		return s
	}
	return unitProperties{
		Type:           str("Type"),
		Result:         str("Result"),
		UnitFileState:  str("UnitFileState"),
		UnitFilePreset: str("UnitFilePreset"),
		FreezerState:   str("FreezerState"),
	}, nil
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
		"org.freedesktop.DBus.Error.Disconnected":
		return false
	}
	return true
}
