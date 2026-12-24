// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"cmp"
	"context"
	"encoding/hex"
	"slices"
	"strings"
)

type unit struct {
	listedUnit
	unitProperties

	typ      string // "service" for ssh.service
	severity severity
	priority uint64
}

func (h *handler) queryUnits(ctx context.Context) ([]unit, error) {
	conn, err := h.connect(ctx)
	if err != nil {
		return nil, err
	}
	defer conn.Close()

	listed, err := conn.ListUnits(ctx)
	if err != nil {
		return nil, err
	}
	units := make([]unit, 0, len(listed))
	for _, l := range listed {
		// One at a time: systemd has one thread, and it has other work.
		props, err := conn.UnitProperties(ctx, l)
		if err != nil {
			return nil, err
		}
		units = append(units, newUnit(l, props))
	}
	return units, nil
}

func newUnit(listed listedUnit, props unitProperties) unit {
	u := unit{listedUnit: listed, unitProperties: props, typ: "unknown"}
	if i := strings.LastIndexByte(listed.ID, '.'); i >= 0 {
		u.typ = listed.ID[i+1:]
	}
	u.severity = unitSeverity(u.typ, listed.LoadState, listed.ActiveState, listed.SubState, props.FreezerState)
	u.ID = decodeEscapes(listed.ID)
	u.Description = decodeEscapes(listed.Description)
	return u
}

// assignPriorities ranks the units by severity, then by type, then by name. The priority is the default sort key.
func assignPriorities(units []unit) {
	order := make([]*unit, len(units))
	for i := range units {
		order[i] = &units[i]
	}
	slices.SortStableFunc(order, func(a, b *unit) int {
		return cmp.Or(compareFold(a.ID, b.ID), strings.Compare(a.ID, b.ID))
	})
	for i, u := range order {
		group := severityRank(u.severity)*(len(unitTypes)+1) + typeRank(u.typ)
		u.priority = uint64(group*len(units) + i)
	}
}

// compareFold compares as strcasecmp() does in the C locale.
func compareFold(a, b string) int {
	for i := range min(len(a), len(b)) {
		if c := cmp.Compare(lowerASCII(a[i]), lowerASCII(b[i])); c != 0 {
			return c
		}
	}
	return cmp.Compare(len(a), len(b))
}

func lowerASCII(c byte) byte {
	if 'A' <= c && c <= 'Z' {
		return c + 'a' - 'A'
	}
	return c
}

// decodeEscapes decodes the escapes that systemd uses in unit names: `dev-disk-by\x2duuid.device` is
// `dev-disk-by-uuid.device`.
func decodeEscapes(s string) string {
	if !strings.Contains(s, `\x`) {
		return s
	}
	var sb strings.Builder
	for i := 0; i < len(s); i++ {
		if strings.HasPrefix(s[i:], `\x`) && len(s) >= i+4 {
			if b, err := hex.DecodeString(s[i+2 : i+4]); err == nil {
				sb.WriteByte(b[0])
				i += 3
				continue
			}
		}
		sb.WriteByte(s[i])
	}
	return sb.String()
}
