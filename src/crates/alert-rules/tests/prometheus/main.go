// SPDX-License-Identifier: GPL-3.0-or-later

// Runs the scripts of src/replay.rs on the rules of Prometheus itself: one step per line, one answer per line.
// A restart does nothing here. Prometheus rebuilds only a part of its state, and Netdata keeps all of it, so the reference
// for a run with restarts is one without.
package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"log"
	"math"
	"os"
	"strconv"
	"time"

	"github.com/prometheus/common/model"
	"github.com/prometheus/common/promslog"
	"github.com/prometheus/prometheus/model/labels"
	"github.com/prometheus/prometheus/model/rulefmt"
	"github.com/prometheus/prometheus/model/value"
	"github.com/prometheus/prometheus/promql"
	"github.com/prometheus/prometheus/promql/parser"
	"github.com/prometheus/prometheus/rules"
	"github.com/prometheus/prometheus/storage"
	"github.com/prometheus/prometheus/template"
	"github.com/prometheus/prometheus/util/teststorage"
)

type series struct {
	Labels  map[string]string    `json:"labels"`
	Samples [][2]json.RawMessage `json:"samples"`
}

type step struct {
	Do     string            `json:"do"`
	Files  [][2]string       `json:"files"`
	Series []series          `json:"series"`
	On     bool              `json:"on"`
	At     int64             `json:"at"`
	Text   string            `json:"text"`
	Labels map[string]string `json:"labels"`
	Value  string            `json:"value"`
}

type message struct {
	Labels map[string]string `json:"labels"`
	To     string            `json:"to"`
}

type runner struct {
	data, results *teststorage.TestStorage
	parser        parser.Parser
	options       *rules.ManagerOptions
	groups        []*rules.Group
	last          map[*rules.Group]int64
	fails         bool
	told          map[string]time.Time
	messages      []message
}

func must(err error) {
	if err != nil {
		log.Fatal(err)
	}
}

func number(text string) float64 {
	if text == "stale" {
		return math.Float64frombits(value.StaleNaN)
	}
	parsed, err := strconv.ParseFloat(text, 64)
	must(err)
	return parsed
}

func (r *runner) query(ctx context.Context, text string, at time.Time) (promql.Vector, error) {
	if r.fails {
		return nil, errors.New("the query failed")
	}
	return rules.EngineQueryFunc(promql.NewEngine(promql.EngineOpts{MaxSamples: 50000000, Timeout: time.Minute, Parser: r.parser}), r.data)(ctx, text, at)
}

// level is how Netdata shows an alert that fires.
func level(alert *rules.Alert) string {
	if alert.Labels.Get("severity") == "critical" {
		return "critical"
	}
	return "warning"
}

// notify tells each change once, as Netdata does. Prometheus sends the same state again and again. An alert that was raised at
// another time is another one.
func (r *runner) notify(_ context.Context, _ string, alerts ...*rules.Alert) {
	for _, alert := range alerts {
		key, to := alert.Labels.String(), "clear"
		told, known := r.told[key]
		if alert.ResolvedAt.IsZero() {
			to = level(alert)
			if known && told.Equal(alert.FiredAt) {
				continue
			}
			r.told[key] = alert.FiredAt
		} else if known {
			delete(r.told, key)
		} else {
			continue
		}
		r.messages = append(r.messages, message{alert.Labels.Map(), to})
	}
}

func (r *runner) check(text string) (*rulefmt.RuleGroups, []error) {
	return rulefmt.Parse([]byte(text), false, model.UTF8Validation, r.parser, promslog.NewNopLogger())
}

func (r *runner) load(files [][2]string) error {
	var groups []*rules.Group
	for _, file := range files {
		parsed, errs := r.check(file[1])
		if len(errs) > 0 {
			return errors.Join(errs...)
		}
		for _, group := range parsed.Groups {
			var all []rules.Rule
			for _, rule := range group.Rules {
				expr, err := r.parser.ParseExpr(rule.Expr)
				must(err)
				if rule.Alert == "" {
					continue
				}
				merged := labels.NewBuilder(labels.FromMap(group.Labels))
				for name, value := range rule.Labels {
					merged.Set(name, value)
				}
				all = append(all, rules.NewAlertingRule(rule.Alert, expr, time.Duration(rule.For), time.Duration(rule.KeepFiringFor),
					merged.Labels(), labels.FromMap(rule.Annotations), labels.EmptyLabels(), "", true, promslog.NewNopLogger()))
			}
			interval := time.Duration(group.Interval)
			if interval == 0 {
				interval = time.Minute
			}
			next := rules.NewGroup(rules.GroupOptions{Name: group.Name, File: file[0], Interval: interval, Limit: group.Limit,
				Rules: all, Opts: r.options, QueryOffset: (*time.Duration)(group.QueryOffset)})
			for _, old := range r.groups {
				if old.File() == file[0] && old.Name() == group.Name {
					next.CopyState(old)
					copyErrors(next, old)
					r.last[next] = r.last[old]
				}
			}
			groups = append(groups, next)
		}
	}
	r.groups = groups
	return nil
}

// copyErrors keeps what Prometheus forgets when a group changes, up to the next evaluation.
func copyErrors(next, old *rules.Group) {
	left := old.AlertingRules()
	for _, rule := range next.AlertingRules() {
		for i, known := range left {
			if known != nil && known.Name() == rule.Name() && labels.Equal(known.Labels(), rule.Labels()) {
				rule.SetLastError(known.LastError())
				left[i] = nil
				break
			}
		}
	}
}

func milliseconds(at time.Time) any {
	if at.IsZero() {
		return nil
	}
	return at.UnixMilli()
}

func (r *runner) run(at int64) any {
	r.messages = []message{}
	alerts, errs := []any{}, []any{}
	for _, group := range r.groups {
		interval := group.Interval().Milliseconds()
		if last, ok := r.last[group]; !ok || at/interval > last/interval {
			r.last[group] = at
			group.Eval(context.Background(), time.UnixMilli(at))
		}
		for _, rule := range group.AlertingRules() {
			for _, alert := range rule.ActiveAlerts() {
				shown := level(alert)
				if alert.State == rules.StatePending {
					shown = "clear"
				}
				alerts = append(alerts, map[string]any{
					"labels": alert.Labels.Map(), "annotations": alert.Annotations.Map(),
					"value": strconv.FormatFloat(alert.Value, 'g', -1, 64), "level": shown,
					"since": milliseconds(alert.ActiveAt), "raised": milliseconds(alert.FiredAt), "calm_since": milliseconds(alert.KeepFiringSince),
				})
			}
			if err := rule.LastError(); err != nil {
				errs = append(errs, map[string]any{"alert": rule.Name(), "error": err.Error()})
			}
		}
	}
	return map[string]any{"messages": r.messages, "alerts": alerts, "errors": errs}
}

func expand(s step) any {
	data := template.AlertTemplateData(s.Labels, map[string]string{}, "", promql.Sample{F: number(s.Value)})
	text := "{{$labels := .Labels}}{{$externalLabels := .ExternalLabels}}{{$externalURL := .ExternalURL}}{{$value := .Value}}" + s.Text
	expander := template.NewTemplateExpander(context.Background(), text, "t", data, 0, nil, nil, nil)
	if err := expander.ParseTest(); err != nil {
		return map[string]any{"refused": err.Error()}
	}
	result, err := expander.Expand()
	if err != nil {
		return map[string]any{"error": err.Error()}
	}
	return map[string]any{"text": result}
}

func (r *runner) step(s step) any {
	switch s.Do {
	case "rules":
		if err := r.load(s.Files); err != nil {
			return map[string]any{"error": err.Error()}
		}
	case "samples":
		appender := r.data.Appender(context.Background())
		for _, one := range s.Series {
			for _, sample := range one.Samples {
				var at int64
				var value string
				must(json.Unmarshal(sample[0], &at))
				must(json.Unmarshal(sample[1], &value))
				_, err := appender.Append(storage.SeriesRef(0), labels.FromMap(one.Labels), at, number(value))
				must(err)
			}
		}
		must(appender.Commit())
	case "fail":
		r.fails = s.On
	case "run":
		return r.run(s.At)
	case "check":
		groups, errs := r.check(s.Text)
		if len(errs) > 0 {
			problems := []string{}
			for _, err := range errs {
				problems = append(problems, err.Error())
			}
			return map[string]any{"problems": problems}
		}
		alerting, recording := 0, 0
		for _, group := range groups.Groups {
			for _, rule := range group.Rules {
				if rule.Alert != "" {
					alerting++
				} else {
					recording++
				}
			}
		}
		return map[string]any{"rules": alerting, "recordings": recording}
	case "expand":
		return expand(s)
	case "restart":
	default:
		log.Fatal("unknown step ", s.Do)
	}
	return map[string]any{}
}

func main() {
	var r *runner
	input := bufio.NewScanner(os.Stdin)
	input.Buffer(nil, 1<<28)
	output := json.NewEncoder(os.Stdout)
	output.SetEscapeHTML(false)
	for input.Scan() {
		var s step
		must(json.Unmarshal(input.Bytes(), &s))
		// "new" starts a script that knows nothing of the one before.
		if s.Do == "new" || r == nil {
			if r != nil {
				must(errors.Join(r.data.Close(), r.results.Close()))
			}
			r = &runner{last: map[*rules.Group]int64{}, told: map[string]time.Time{}, parser: parser.NewParser(parser.Options{})}
			var err error
			r.data, err = teststorage.NewWithError()
			must(err)
			r.results, err = teststorage.NewWithError()
			must(err)
			r.options = &rules.ManagerOptions{QueryFunc: r.query, NotifyFunc: r.notify, Context: context.Background(),
				Appendable: r.results, Queryable: r.data, ResendDelay: time.Minute, Logger: promslog.NewNopLogger(),
				DefaultRuleQueryOffset: func() time.Duration { return 0 }}
		}
		if s.Do == "new" {
			must(output.Encode(map[string]any{}))
			continue
		}
		must(output.Encode(r.step(s)))
	}
	must(input.Err())
}
