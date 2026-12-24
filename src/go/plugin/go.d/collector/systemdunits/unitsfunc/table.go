// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"cmp"
	"time"

	"github.com/netdata/netdata/go/plugins/pkg/funcapi"
)

type column struct {
	id    string
	field funcapi.Column
	value func(*unit) any
}

func infoResponse() map[string]any {
	return map[string]any{
		"status":      200,
		"type":        "table",
		"has_history": false,
		"help":        functionHelp,
	}
}

func tableResponse(units []unit, now time.Time) map[string]any {
	columns := tableColumns()

	fields := make(map[string]any, len(columns))
	for i, col := range columns {
		col.field.Index = i
		fields[col.id] = col.field.BuildColumn()
	}
	rows := make([][]any, 0, len(units))
	for i := range units {
		row := make([]any, 0, len(columns))
		for _, col := range columns {
			row = append(row, col.value(&units[i]))
		}
		rows = append(rows, row)
	}

	resp := infoResponse()
	resp["update_every"] = updateEvery
	resp["columns"] = fields
	resp["data"] = rows
	resp["default_sort_column"] = "priority"
	resp["charts"] = map[string]funcapi.ChartConfig{
		"count": {Name: "count", Type: "stacked-bar", Columns: []string{"count"}},
	}
	resp["default_charts"] = funcapi.DefaultCharts{
		{Chart: "count", GroupBy: "activeState"},
		{Chart: "count", GroupBy: "subState"},
	}.Build()
	// A struct, because a map would change the order in which clients get the options.
	resp["group_by"] = struct {
		Type     funcapi.GroupByConfig `json:"type"`
		SubState funcapi.GroupByConfig `json:"subState"`
	}{
		Type: funcapi.GroupByConfig{
			Name:    "Top Down Tree",
			Columns: []string{"type", "loadState", "activeState", "subState"},
		},
		SubState: funcapi.GroupByConfig{
			Name:    "Bottom Up Tree",
			Columns: []string{"subState", "activeState", "loadState", "type"},
		},
	}
	resp["expires"] = now.Unix() + 1
	return resp
}

func tableColumns() []column {
	const (
		visible    = true
		multi      = funcapi.FieldFilterMultiselect
		noFilter   = funcapi.FieldFilterNone
		typeString = funcapi.FieldTypeString
		typeInt    = funcapi.FieldTypeInteger
	)
	field := func(name string, typ funcapi.FieldType, filter funcapi.FieldFilter) funcapi.Column {
		return funcapi.Column{Name: name, Type: typ, Filter: filter, Sortable: true}
	}
	wrapped := func(c funcapi.Column, fullWidth bool) funcapi.Column {
		c.Wrap, c.FullWidth = true, fullWidth
		return c
	}
	state := func(name string) funcapi.Column {
		c := field(name, typeString, multi)
		c.Visible, c.DefaultExpandedFilter = true, true
		return c
	}
	property := func(name string, visible bool) funcapi.Column {
		c := wrapped(field(name, typeString, multi), false)
		c.Visible = visible
		return c
	}
	id := wrapped(field("Unit ID", typeString, noFilter), true)
	id.Visible, id.UniqueKey = true, true
	description := wrapped(field("Unit Description", typeString, noFilter), true)
	description.Visible = true
	rowOptions := funcapi.Column{
		Name:          "rowOptions",
		Type:          funcapi.FieldTypeNone,
		Visualization: funcapi.FieldVisualRowOptions,
		Dummy:         true,
	}

	return []column{
		{"id", id, func(u *unit) any { return text(u.ID) }},
		{"rowOptions", rowOptions, func(u *unit) any { return map[string]string{"severity": u.severity.String()} }},
		{"type", state("Unit Type"), func(u *unit) any { return text(u.typ) }},
		{"description", description, func(u *unit) any { return text(u.Description) }},
		{"loadState", state("Unit Load State"), func(u *unit) any { return text(u.LoadState) }},
		{"activeState", state("Unit Active State"), func(u *unit) any { return text(u.ActiveState) }},
		{"subState", state("Unit Sub State"), func(u *unit) any { return text(u.SubState) }},
		{"following", wrapped(field("Unit Following", typeString, noFilter), false), func(u *unit) any { return text(u.Following) }},
		{"path", wrapped(field("Unit Path", typeString, noFilter), true), func(u *unit) any { return text(string(u.Path)) }},
		{"jobId", field("Unit Job ID", typeInt, noFilter), func(u *unit) any { return u.JobID }},
		{"jobType", field("Unit Job Type", typeString, multi), func(u *unit) any { return text(u.JobType) }},
		{"jobPath", wrapped(field("Unit Job Path", typeString, noFilter), true), func(u *unit) any { return text(string(u.JobPath)) }},
		{"ServiceType", property("Service Type", visible), func(u *unit) any { return text(u.Type) }},
		{"Result", property("Result", visible), func(u *unit) any { return text(u.Result) }},
		{"Enabled", property("Unit File State", !visible), func(u *unit) any { return text(u.UnitFileState) }},
		{"Preset", property("Unit File Preset", !visible), func(u *unit) any { return text(u.UnitFilePreset) }},
		{"FreezerState", property("Freezer State", !visible), func(u *unit) any { return text(u.FreezerState) }},
		{"priority", field("Priority", typeInt, noFilter), func(u *unit) any { return u.priority }},
		{"count", field("Count", typeInt, noFilter), func(*unit) any { return 1 }},
	}
}

func text(s string) string { return cmp.Or(s, "-") }
