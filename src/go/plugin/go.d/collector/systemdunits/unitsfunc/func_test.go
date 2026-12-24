// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/netdata/netdata/go/plugins/pkg/funcapi"
	"github.com/netdata/netdata/go/plugins/plugin/go.d/pkg/collecttest"

	"github.com/godbus/dbus/v5"
	"github.com/santhosh-tekuri/jsonschema/v6"
	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

func request(args ...string) funcapi.RawMethodRequest {
	return funcapi.RawMethodRequest{Method: methodID, Info: slices.Contains(args, "info"), Args: args}
}

func decodeResponse(t *testing.T, resp *funcapi.FunctionResponse) map[string]any {
	t.Helper()
	require.NotNil(t, resp.RawResponse, "status %d: %s", resp.Status, resp.Message)
	raw, err := json.Marshal(resp.RawResponse)
	require.NoError(t, err)
	var decoded map[string]any
	require.NoError(t, json.Unmarshal(raw, &decoded))
	return decoded
}

func TestFunction_AnswersAsTheCPlugin(t *testing.T) {
	systemd := &fakeSystemd{units: goldenUnits()}
	systemd.start(t)
	golden, err := os.ReadFile("testdata/systemd-units.plugin.json")
	require.NoError(t, err)
	var want map[string]any
	require.NoError(t, json.Unmarshal(golden, &want))

	h := newHandler()
	h.now = func() time.Time { return time.Unix(int64(want["expires"].(float64))-1, 0) }
	resp := h.HandleRaw(t.Context(), request())
	got := decodeResponse(t, resp)

	wantRows, gotRows := want["data"].([]any), got["data"].([]any)
	require.Len(t, gotRows, len(wantRows))
	for i := range wantRows {
		assert.Equal(t, wantRows[i], gotRows[i])
	}
	delete(want, "data")
	delete(got, "data")
	assert.Equal(t, want, got)

	raw, err := json.Marshal(resp.RawResponse["group_by"])
	require.NoError(t, err)
	assert.Less(t, bytes.Index(raw, []byte("Top Down")), bytes.Index(raw, []byte("Bottom Up")))
}

// GetAll would be one call for each unit, but it costs systemd many times more than these.
func TestFunction_AsksOnlyForPropertiesOfTheType(t *testing.T) {
	unitProperties := []string{"Unit UnitFileState", "Unit UnitFilePreset", "Unit FreezerState"}
	tests := map[string][]string{
		"service":   {"Service Result", "Service Type"},
		"mount":     {"Mount Result", "Mount Type"},
		"socket":    {"Socket Result"},
		"automount": {"Automount Result"},
		"swap":      {"Swap Result"},
		"timer":     {"Timer Result"},
		"path":      {"Path Result"},
		"scope":     {"Scope Result"},
		"target":    nil,
		"device":    nil,
		"slice":     nil,
	}
	require.Len(t, tests, len(unitTypes))
	for typ, typeProperties := range tests {
		t.Run(typ, func(t *testing.T) {
			units := []fakeUnit{
				{listedUnit: listedUnit{ID: "a." + typ, Path: "/a", JobPath: "/"}, props: unitProps("running")},
				{listedUnit: listedUnit{ID: "gone." + typ, Path: "/gone", JobPath: "/"}},
			}
			systemd := &fakeSystemd{units: units}
			systemd.start(t)

			resp := decodeResponse(t, newHandler().HandleRaw(t.Context(), request()))
			assert.Len(t, resp["data"], len(units))

			want := []string{"Hello /org/freedesktop/DBus", "ListUnits /org/freedesktop/systemd1"}
			for _, u := range units {
				for _, property := range slices.Concat(unitProperties, typeProperties) {
					want = append(want, "Get "+string(u.Path)+" org.freedesktop.systemd1."+property)
				}
			}
			calls, flags := systemd.recorded()
			assert.Equal(t, want, calls)
			for i, f := range flags[1:] {
				assert.Equal(t, dbus.FlagNoAutoStart, f, "neither activation nor polkit prompts: %s", calls[i+1])
			}
		})
	}
}

// dbus-daemon allows 128 calls without a reply for one connection.
func TestFunction_LimitsCallsInFlight(t *testing.T) {
	systemd := &fakeSystemd{units: goldenUnits(), silentMethod: "Get"}
	systemd.start(t)
	ctx, cancel := context.WithTimeout(t.Context(), 300*time.Millisecond)
	defer cancel()

	assert.Equal(t, 504, newHandler().HandleRaw(ctx, request()).Status)

	calls, _ := systemd.recorded()
	assert.Len(t, calls, 2+32, "Hello, ListUnits and the calls without a reply")
}

func TestFunction_InfoAndHelpDoNotCallSystemd(t *testing.T) {
	h := newHandler()
	h.connect = func(context.Context) (systemdConn, error) {
		t.Error("connected to the bus")
		return nil, assert.AnError
	}
	for _, arg := range []string{"info", "help"} {
		assert.Equal(t, map[string]any{
			"status":      200.0,
			"type":        "table",
			"has_history": false,
			"help":        "View the status of systemd units",
		}, decodeResponse(t, h.HandleRaw(t.Context(), request(arg))), arg)
	}
}

func TestFunction_Errors(t *testing.T) {
	tests := map[string]struct {
		systemd    *fakeSystemd // nil: no bus
		timeout    time.Duration
		cancel     bool
		wantStatus int
		wantText   string
	}{
		"no bus": {
			wantStatus: 503,
			wantText:   "cannot connect to the D-Bus system bus",
		},
		"bus without systemd": {
			systemd:    &fakeSystemd{listError: "org.freedesktop.DBus.Error.ServiceUnknown"},
			wantStatus: 503,
			wantText:   "systemd does not list its units",
		},
		"systemd stops during the request": {
			systemd: &fakeSystemd{
				units:         goldenUnits()[:3],
				propertyError: "org.freedesktop.DBus.Error.NoReply",
			},
			wantStatus: 503,
			wantText:   "systemd does not return the properties",
		},
		"bus refuses more calls": {
			systemd: &fakeSystemd{
				units:         goldenUnits()[:3],
				propertyError: "org.freedesktop.DBus.Error.LimitsExceeded",
			},
			wantStatus: 503,
			wantText:   "systemd does not return the properties",
		},
		"bus closes during the request": {
			systemd:    &fakeSystemd{units: goldenUnits()[:3], closeAfter: 4},
			wantStatus: 503,
			wantText:   "systemd does not return the properties",
		},
		"timeout while signing in": {
			systemd:    &fakeSystemd{silentAuth: true},
			timeout:    50 * time.Millisecond,
			wantStatus: 504,
			wantText:   "timed out",
		},
		"timeout while listing": {
			systemd:    &fakeSystemd{silentMethod: "ListUnits"},
			timeout:    50 * time.Millisecond,
			wantStatus: 504,
			wantText:   "timed out",
		},
		"cancelled while reading properties": {
			systemd:    &fakeSystemd{units: goldenUnits()[:3], silentMethod: "Get"},
			timeout:    50 * time.Millisecond,
			cancel:     true,
			wantStatus: 499,
			wantText:   "cancelled",
		},
	}
	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			if test.systemd != nil {
				test.systemd.start(t)
			} else {
				t.Setenv(busAddressEnv, "unix:path="+t.TempDir()+"/bus")
			}
			ctx, cancel := context.WithCancel(t.Context())
			defer cancel()
			switch {
			case test.cancel:
				time.AfterFunc(test.timeout, cancel)
			case test.timeout != 0:
				ctx, cancel = context.WithTimeout(ctx, test.timeout)
				defer cancel()
			}

			done := make(chan *funcapi.FunctionResponse, 1)
			go func() { done <- newHandler().HandleRaw(ctx, request()) }()
			select {
			case resp := <-done:
				assert.Nil(t, resp.RawResponse)
				assert.Equal(t, test.wantStatus, resp.Status)
				assert.Contains(t, resp.Message, test.wantText)
			case <-time.After(10 * time.Second):
				t.Fatal("still waiting for systemd")
			}
		})
	}
}

// The info response is not checked: that of the C plugin has no version and no parameters, which the schema wants.
func TestFunction_MatchesUISchema(t *testing.T) {
	raw, err := os.ReadFile("../../../../../../plugins.d/FUNCTION_UI_SCHEMA.json")
	require.NoError(t, err)
	var document any
	require.NoError(t, json.Unmarshal(raw, &document))
	compiler := jsonschema.NewCompiler()
	require.NoError(t, compiler.AddResource("function.json", document))
	schema, err := compiler.Compile("function.json")
	require.NoError(t, err)

	(&fakeSystemd{units: goldenUnits()}).start(t)
	assert.NoError(t, schema.Validate(any(decodeResponse(t, newHandler().HandleRaw(t.Context(), request())))))
}

func TestMetadataDocumentsFunction(t *testing.T) {
	metadata, err := os.ReadFile("../metadata.yaml")
	require.NoError(t, err)
	module, err := collecttest.DecodeMetadataModule(metadata, "")
	require.NoError(t, err)

	provider := newProvider(newAvailability())
	methods := provider.Functions()
	require.Len(t, methods, 1)
	fields := make(map[string]any)
	for i, col := range tableColumns() {
		col.field.Index = i
		fields[col.id] = col.field.BuildColumn()
	}
	columns, err := collecttest.FunctionResponseColumns(&funcapi.FunctionResponse{Columns: fields})
	require.NoError(t, err)
	assert.NoError(t, collecttest.CheckMetadataFunctionsMatch(module.Functions, []collecttest.ImplementedFunction{{
		ID:         methods[0].ID,
		PublicName: funcapi.FunctionName(provider.ID, methods[0]),
		Columns:    columns,
	}}, false))
}

func TestUnitSeverity(t *testing.T) {
	tests := map[string]struct {
		typ, load, active, sub, freezer string
		want                            severity
	}{
		"running":                        {"service", "loaded", "active", "running", "running", severityNormal},
		"idle":                           {"service", "loaded", "inactive", "dead", "running", severityDebug},
		"failed":                         {"service", "loaded", "failed", "failed", "running", severityCritical},
		"missing units stay unimportant": {"service", "not-found", "failed", "failed", "running", severityNotice},
		"masked units stay unimportant":  {"service", "masked", "failed", "failed", "frozen", severityDebug},
		"frozen":                         {"scope", "loaded", "active", "running", "frozen", severityWarning},
		"no freezer":                     {"scope", "loaded", "active", "running", "", severityNormal},
		// The C plugin forgets this state, so it is a warning there. The other types have a notice for it.
		"socket is cleaned": {"socket", "loaded", "maintenance", "cleaning", "running", severityNotice},
	}
	for name, test := range tests {
		t.Run(name, func(t *testing.T) {
			assert.Equal(t, test.want, unitSeverity(test.typ, test.load, test.active, test.sub, test.freezer))
		})
	}
}

func TestAssignPriorities(t *testing.T) {
	ids := []string{"b.service", "x.unknown", "a.mount", "B.service", "a.service", "failed.scope"}
	units := make([]unit, 0, len(ids))
	for _, id := range ids {
		units = append(units, newUnit(listedUnit{ID: id}, unitProperties{}))
		units[len(units)-1].severity = severityNormal
	}
	units[len(units)-1].severity = severityCritical

	assignPriorities(units)

	slices.SortFunc(units, func(a, b unit) int { return int(a.priority) - int(b.priority) })
	var got []string
	for _, u := range units {
		got = append(got, u.ID)
	}
	assert.Equal(t, "failed.scope a.service B.service b.service a.mount x.unknown", strings.Join(got, " "))
}
