// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"fmt"
	"maps"
	"slices"
	"strings"

	"github.com/godbus/dbus/v5"
)

// goldenUnits has every state that systemd-units.plugin knows, and the names and values that need care. The answer of
// that plugin to these units is in testdata/systemd-units.plugin.json.
func goldenUnits() []fakeUnit {
	var units []fakeUnit
	add := func(id, load, active, sub string, props map[string]dbus.Variant) {
		n := len(units)
		switch typ := id[strings.LastIndexByte(id, '.')+1:]; typ {
		case "service", "mount":
		case "device", "slice", "target":
			delete(props, "Type")
			delete(props, "Result")
		default:
			delete(props, "Type")
		}
		units = append(units, fakeUnit{
			listedUnit: listedUnit{
				ID:          id,
				Description: "Unit " + id,
				LoadState:   load,
				ActiveState: active,
				SubState:    sub,
				Path:        dbus.ObjectPath(fmt.Sprintf("/org/freedesktop/systemd1/unit/u%d", n)),
				JobPath:     "/",
			},
			props: props,
		})
	}

	for _, typ := range slices.Sorted(maps.Keys(subStateSeverity)) {
		for i, sub := range append(slices.Sorted(maps.Keys(subStateSeverity[typ])), "not-known") {
			if typ == "socket" && sub == "cleaning" {
				continue // see TestUnitSeverity
			}
			add(fmt.Sprintf("sub-%d.%s", i, typ), "loaded", "active", sub, unitProps("running"))
		}
	}
	for _, load := range []string{"loaded", "stub", "not-found", "bad-setting", "error", "merged", "masked", "not-known"} {
		for _, active := range append(slices.Sorted(maps.Keys(activeStateSeverity)), "not-known") {
			add(fmt.Sprintf("%s-%s.service", load, active), load, active, "running", unitProps("running"))
		}
		add(load+"-dead.mount", load, "inactive", "dead", unitProps("running"))
		add(load+"-failed.mount", load, "failed", "failed", unitProps("running"))
	}
	for _, freezer := range []string{"running", "freezing", "frozen", "thawing", "frozen-by-parent"} {
		add(freezer+".slice", "loaded", "active", "active", unitProps(freezer))
		add(freezer+"-masked.slice", "masked", "inactive", "dead", unitProps(freezer))
	}

	add(`dev-disk-by\x2duuid-DE44\x2dCEE0.device`, "loaded", "active", "plugged", unitProps("running"))
	units[len(units)-1].Following = "sys-devices-virtual-block-dm\\x2d0.device"
	add(`caf\xc3\xa9.service`, "loaded", "active", "running", unitProps("running"))
	add(`not\xhex\x2.service`, "loaded", "active", "running", unitProps("running"))
	add("b_under.service", "loaded", "active", "running", unitProps("running"))
	add("B-upper.service", "loaded", "active", "running", unitProps("running"))
	add("b.service", "loaded", "active", "running", unitProps("running"))
	units[len(units)-1].Description = `<b> & "quotes" \x41 ` + "\ttab"
	add("getty@tty1.service", "loaded", "activating", "start", unitProps("running"))
	units[len(units)-1].JobID = 4294967295
	units[len(units)-1].JobType = "start"
	units[len(units)-1].JobPath = "/org/freedesktop/systemd1/job/4294967295"

	add("mount-type.mount", "loaded", "active", "mounted", map[string]dbus.Variant{
		"Type":           dbus.MakeVariant("ext4"),
		"Result":         dbus.MakeVariant("success"),
		"UnitFileState":  dbus.MakeVariant("generated"),
		"UnitFilePreset": dbus.MakeVariant("disabled"),
		"FreezerState":   dbus.MakeVariant("running"),
	})
	add("empty-properties.target", "loaded", "active", "active", map[string]dbus.Variant{
		"UnitFileState":  dbus.MakeVariant(""),
		"UnitFilePreset": dbus.MakeVariant(""),
	})
	add("systemd-245.service", "loaded", "active", "running", map[string]dbus.Variant{
		"Type":   dbus.MakeVariant("simple"),
		"Result": dbus.MakeVariant("success"),
	})
	add("other-types.service", "loaded", "active", "running", map[string]dbus.Variant{
		"Type":      dbus.MakeVariant("simple"),
		"Result":    dbus.MakeVariant(uint32(1)),
		"Transient": dbus.MakeVariant(true),
		"Requires":  dbus.MakeVariant([]string{"a.service"}),
		"ExecStart": dbus.MakeVariant([]struct {
			Path string
			Args []string
		}{{"/bin/true", []string{"true"}}}),
	})
	add("gone.service", "loaded", "active", "running", nil)
	return units
}

func unitProps(freezer string) map[string]dbus.Variant {
	return map[string]dbus.Variant{
		"Id":             dbus.MakeVariant("ignored"),
		"Type":           dbus.MakeVariant("notify"),
		"Result":         dbus.MakeVariant("success"),
		"UnitFileState":  dbus.MakeVariant("enabled"),
		"UnitFilePreset": dbus.MakeVariant("enabled"),
		"FreezerState":   dbus.MakeVariant(freezer),
		"MemoryCurrent":  dbus.MakeVariant(uint64(1)),
	}
}
