// SPDX-License-Identifier: GPL-3.0-or-later

//go:build linux

package unitsfunc

import "slices"

type severity int

const (
	severityDebug severity = iota
	severityNormal
	severityNotice
	severityWarning
	severityCritical
)

func (s severity) String() string {
	return [...]string{"debug", "normal", "notice", "warning", "critical"}[s]
}

func severityRank(s severity) int { return int(severityCritical - s) }

// unitTypes is the order of the types among units of the same severity.
var unitTypes = []string{
	"service", "mount", "swap", "socket", "target", "device", "automount", "timer", "path", "slice", "scope",
}

// typeRank places unknown types last.
func typeRank(typ string) int {
	if i := slices.Index(unitTypes, typ); i >= 0 {
		return i
	}
	return len(unitTypes)
}

// A state that is not in these maps is a warning, because this version does not know what it means.
var (
	activeStateSeverity = map[string]severity{
		"active":       severityNormal,
		"inactive":     severityDebug,
		"maintenance":  severityNotice,
		"reloading":    severityWarning,
		"activating":   severityWarning,
		"deactivating": severityWarning,
		"failed":       severityCritical,
	}

	subStateSeverity = map[string]map[string]severity{
		"service": {
			"running":                    severityNormal,
			"exited":                     severityNormal,
			"dead":                       severityDebug,
			"dead-before-auto-restart":   severityDebug,
			"condition":                  severityNotice,
			"start-pre":                  severityNotice,
			"start":                      severityNotice,
			"start-post":                 severityNotice,
			"reload":                     severityNotice,
			"reload-signal":              severityNotice,
			"reload-notify":              severityNotice,
			"dead-resources-pinned":      severityNotice,
			"cleaning":                   severityNotice,
			"stop":                       severityWarning,
			"stop-watchdog":              severityWarning,
			"stop-sigterm":               severityWarning,
			"stop-sigkill":               severityWarning,
			"stop-post":                  severityWarning,
			"final-watchdog":             severityWarning,
			"final-sigterm":              severityWarning,
			"final-sigkill":              severityWarning,
			"auto-restart":               severityWarning,
			"auto-restart-queued":        severityWarning,
			"failed":                     severityCritical,
			"failed-before-auto-restart": severityCritical,
		},
		"mount": {
			"mounted":            severityNormal,
			"dead":               severityDebug,
			"mounting":           severityNotice,
			"mounting-done":      severityNotice,
			"remounting":         severityNotice,
			"unmounting":         severityNotice,
			"cleaning":           severityNotice,
			"remounting-sigterm": severityWarning,
			"remounting-sigkill": severityWarning,
			"unmounting-sigterm": severityWarning,
			"unmounting-sigkill": severityWarning,
			"failed":             severityCritical,
		},
		"swap": {
			"active":               severityNormal,
			"dead":                 severityDebug,
			"activating":           severityNotice,
			"activating-done":      severityNotice,
			"deactivating":         severityNotice,
			"cleaning":             severityNotice,
			"deactivating-sigterm": severityWarning,
			"deactivating-sigkill": severityWarning,
			"failed":               severityCritical,
		},
		"socket": {
			"running":          severityNormal,
			"listening":        severityNormal,
			"dead":             severityDebug,
			"start-pre":        severityNotice,
			"start-chown":      severityNotice,
			"start-post":       severityNotice,
			"stop-pre":         severityNotice,
			"stop-post":        severityNotice,
			"cleaning":         severityNotice,
			"stop-pre-sigterm": severityWarning,
			"stop-pre-sigkill": severityWarning,
			"final-sigterm":    severityWarning,
			"final-sigkill":    severityWarning,
			"failed":           severityCritical,
		},
		"target": {
			"active": severityNormal,
			"dead":   severityDebug,
		},
		"device": {
			"plugged":   severityNormal,
			"dead":      severityDebug,
			"tentative": severityNotice,
		},
		"automount": {
			"waiting": severityNormal,
			"running": severityNormal,
			"dead":    severityDebug,
			"failed":  severityCritical,
		},
		"timer": {
			"waiting": severityNormal,
			"running": severityNormal,
			"dead":    severityDebug,
			"elapsed": severityWarning,
			"failed":  severityCritical,
		},
		"path": {
			"waiting": severityNormal,
			"running": severityNormal,
			"dead":    severityDebug,
			"failed":  severityCritical,
		},
		"slice": {
			"active": severityNormal,
			"dead":   severityDebug,
		},
		"scope": {
			"running":      severityNormal,
			"dead":         severityDebug,
			"start-chown":  severityNotice,
			"abandoned":    severityNotice,
			"stop-sigterm": severityWarning,
			"stop-sigkill": severityWarning,
			"failed":       severityCritical,
		},
	}
)

// unitSeverity starts from the load state, which also sets a limit, and lets the other states raise the severity.
func unitSeverity(typ, loadState, activeState, subState, freezerState string) severity {
	s, limit := severityWarning, severityCritical
	switch loadState {
	case "loaded":
		s = severityNormal
	case "error", "bad-setting":
		s = severityCritical
	case "not-found":
		s, limit = severityNotice, severityNotice
	case "merged", "masked", "stub":
		s, limit = severityDebug, severityDebug
	}

	apply := func(state severity) {
		switch {
		case state == severityDebug:
			// An idle unit is less important only if nothing else is wrong with it.
			if s == severityNormal {
				s = severityDebug
			}
		case s < state && state != severityNormal:
			s = min(state, limit)
		}
	}
	apply(knownOrWarning(activeStateSeverity, activeState))
	// systemd below version 246 does not have the freezer.
	if freezerState != "" && freezerState != "running" {
		apply(severityWarning)
	}
	apply(knownOrWarning(subStateSeverity[typ], subState))
	return s
}

func knownOrWarning(states map[string]severity, state string) severity {
	if s, ok := states[state]; ok {
		return s
	}
	return severityWarning
}
