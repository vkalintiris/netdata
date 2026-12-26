#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The rules of Netdata beside those of Prometheus: the same scripts through `alert-replay` and through the program in this directory.

    compare.py REPLAY ORACLE random [--scripts N] [--seed N]    random rules, data, gaps, reloads, failures and restarts
    compare.py REPLAY ORACLE files DIRECTORY...                 which rule files are accepted, and what their texts say
"""
import argparse, json, math, pathlib, random, subprocess, sys

START = 1_700_000_000_000
MINUTE = 60_000


def play(program, steps):
    done = subprocess.run([program], input="".join(json.dumps(step) + "\n" for step in steps), capture_output=True, text=True)
    if done.returncode:
        sys.exit(f"{program} failed: {done.stderr[-2000:]}")
    return [json.loads(line) for line in done.stdout.splitlines()]


def number(text):
    value = float(text)
    return "NaN" if math.isnan(value) else value


def state(answer, unique):
    """What must be equal after a run. Without unique names Prometheus cannot store both alerts in its series ALERTS, and says so."""
    alerts = []
    for alert in answer["alerts"]:
        since = alert["since"][0] if isinstance(alert["since"], list) else alert["since"]
        alerts.append((sorted(alert["labels"].items()), sorted(alert["annotations"].items()), alert["level"], str(number(alert["value"])), since,
                       alert["raised"], alert["calm_since"]))
    return sorted(alerts, key=str), sorted(error["alert"] for error in answer["errors"]) if unique else None


def messages(answer, before=()):
    """Without the ends that only Netdata tells: of an alert whose rule is another one now or is gone, or has too many alerts. In Prometheus the last message says until when it counts.
    `before`: the labels of the alerts that were firing. Prometheus tells such an alert again when another rule has it now."""
    return sorted((sorted(message["labels"].items()), message["to"]) for message in answer["messages"]
                  if message.get("reason") not in ("rule changed", "limit") and not (message["to"] != "clear" and sorted(message["labels"].items()) in before))


EXPRESSIONS = ["m > 5", "m", "m < 3", 'm{a="1"} > 4', "sum by (a) (m) > 12", "sum(m) > 20", "m > n", "m / n > 1", "absent(m)", "vector(1)", "vector(time()) % 600 < 240", "m > 1 > 2 >",
               "count(m) < 4", "changes(m[3m]) > 1", "m > 5 or n > 7", 'label_replace(m, "a", "x", "", "") > 6', "m / 0", "0 / (m - m)", "m > bool 5", "n unless m > 5",
               "avg_over_time(m[5m]) > 5", "vector(scalar(sum(m))) > 20", "last_over_time(m[2m]) > 6"]
TEXTS = ["critical", "{{ $labels.a }}", "{{ $value }}", "{{ $value | humanize }}", "x", "{{ if gt $value 7.0 }}high{{ else }}low{{ end }}", "", "{{ with $labels.b }}{{ . }}{{ end }}",
         '{{ $value | printf "%.1f" }}', '{{ printf "%d %s" $value }}', '{{ printf "%s" "a" 3 true }}', '{{ $labels.a | printf "%f|%5d|%v" }}', '{{/* }} " */}}y',
         '{{- /* a */ -}} z', '{{ $value | printf "%s %v" "x" }}']
WAITS = ["0s", "1m", "2m", "5m", "90s"]


def random_rule(draw, name):
    rule = {"alert": name, "expr": draw.choice(EXPRESSIONS)}
    if draw.random() < 0.6:
        rule["for"] = draw.choice(WAITS)
    if draw.random() < 0.5:
        rule["keep_firing_for"] = draw.choice(WAITS)
    if draw.random() < 0.5:
        rule["labels"] = {draw.choice(["severity", "a", "alertname", "c"]): draw.choice(TEXTS) for _ in range(draw.randint(1, 2))}
    if draw.random() < 0.5:
        rule["annotations"] = {"summary": draw.choice(TEXTS)}
    return rule


def random_group(draw, name, rules):
    group = {"name": name, "rules": rules}
    if draw.random() < 0.6:
        group["interval"] = draw.choice(["30s", "1m", "2m"])
    if draw.random() < 0.2:
        group["limit"] = draw.randint(1, 4)
    if draw.random() < 0.2:
        group["labels"] = {"team": draw.choice(TEXTS)}
    if draw.random() < 0.2:
        group["query_offset"] = draw.choice(["30s", "1m"])
    return group


def changed(draw, groups):
    groups = json.loads(json.dumps(groups))
    for _ in range(draw.randint(1, 3)):
        group = draw.choice(groups)
        what = draw.random()
        if what < 0.5 and group["rules"]:
            rule = draw.choice(group["rules"])
            rule.update({draw.choice(["for", "keep_firing_for"]): draw.choice(WAITS)} if what < 0.35 else {"expr": draw.choice(EXPRESSIONS)})
        elif what < 0.6:
            draw.shuffle(group["rules"])
        elif what < 0.7 and len(group["rules"]) > 1:
            group["rules"].pop()
        elif what < 0.8:
            group["rules"].append(random_rule(draw, f"extra{draw.randint(0, 3)}"))
        elif what < 0.85:
            group["name"] += "x"
        elif what < 0.93:
            group["interval"] = draw.choice(["30s", "1m", "2m"])
        elif group["rules"]:
            draw.choice(group["rules"])["labels"] = {"c": draw.choice(TEXTS)}
    return groups


def random_script(seed):
    draw = random.Random(seed)
    same_names = draw.random() < 0.15
    groups = [random_group(draw, f"g{g}", [random_rule(draw, "same" if same_names else f"r{g}{r}") for r in range(draw.randint(1, 3))]) for g in range(draw.randint(1, 2))]
    series = []
    for name in "mn":
        for a in "12":
            for b in "xy":
                if draw.random() < 0.15:
                    continue
                samples, value, at, silent = [], draw.uniform(0, 10), START - 10 * MINUTE, 0
                while at < START + 60 * MINUTE:
                    silent = silent - 1 if silent else (draw.randint(1, 30) if draw.random() < 0.03 else 0)
                    value = min(10, max(0, value + draw.uniform(-2, 2)))
                    if silent and samples and samples[-1][1] != "stale" and draw.random() < 0.5:
                        samples.append([at, "stale"])
                    if not silent:
                        samples.append([at, "NaN" if draw.random() < 0.01 else repr(round(value, 2))])
                    at += 30_000
                series.append({"labels": {"__name__": name, "a": a, "b": b}, "samples": samples})
    steps = [{"do": "new"}, {"do": "samples", "series": series}, {"do": "rules", "files": [["f", json.dumps({"groups": groups})]]}]
    at = START
    while at < START + 60 * MINUTE:
        steps.append({"do": "run", "at": at})
        at += draw.choice([30_000] * 12 + [31_000, 60_000, 5 * MINUTE, 17 * MINUTE])
        what = draw.random()
        if what < 0.03:
            groups = changed(draw, groups)
            steps.append({"do": "rules", "files": [["f", json.dumps({"groups": groups})]]})
        elif what < 0.05:
            steps.append({"do": "fail", "on": draw.random() < 0.4})
        elif what < 0.08:
            steps.append({"do": "restart"})
    return steps, not same_names and "extra" not in json.dumps(steps)


def compare_random(replay, oracle, scripts, seed):
    all_steps, all_places = [], []
    for number_ in range(seed, seed + scripts):
        steps, unique = random_script(number_)
        all_steps += steps
        all_places += [(number_, index, unique) for index in range(len(steps))]
    ours, theirs = play(replay, all_steps), play(oracle, all_steps)
    runs = raised = kept = pending = ends = failed = 0
    bad, firing = {}, []
    for step, (script, index, unique), our, their in zip(all_steps, all_places, ours, theirs, strict=True):
        if script in bad:
            continue
        if step["do"] == "new":
            firing = []
        if step["do"] != "run":
            if ("error" in our) != ("error" in their):
                bad[script] = (index, step, our, their)
            continue
        runs += 1
        failed += len(their["errors"])
        raised += sum(alert["level"] != "clear" for alert in their["alerts"])
        pending += sum(alert["level"] == "clear" for alert in their["alerts"])
        kept += sum(alert["calm_since"] is not None for alert in their["alerts"])
        ends += sum(message["to"] == "clear" for message in their["messages"])
        if state(our, unique) != state(their, unique) or (unique and messages(our) != messages(their, firing)):
            bad[script] = (index, step, our, their)
        firing = [sorted(alert["labels"].items()) for alert in their["alerts"] if alert["level"] != "clear"]
    print(f"{scripts} scripts, {runs} runs: {raised} firing, {pending} pending, {kept} kept firing, {ends} ends, {failed} failed evaluations; {len(bad)} scripts differ")
    for script, (index, step, our, their) in list(bad.items())[:3]:
        print(f"\nscript {script}, step {index}: {step}\n  ours   {state(our, True) if 'alerts' in our else our}\n         {messages(our) if 'messages' in our else ''}"
              f"\n  theirs {state(their, True) if 'alerts' in their else their}\n         {messages(their) if 'messages' in their else ''}")
    return not bad


VALUES = ["0", "1", "-1", "0.05", "91.25", "1234.5678", "100000", "1e6", "123456789", "1e21", "1e-7", "3e-5", "86399", "90061.5", "-3725", "NaN", "+Inf", "-Inf", "0.999", "1024", "1048576"]


def texts(node):
    if isinstance(node, dict):
        if "alert" in node:
            for part in ("labels", "annotations"):
                if isinstance(node.get(part), dict):
                    yield from (str(text) for text in node[part].values() if "{{" in str(text))
        for value in node.values():
            yield from texts(value)
    elif isinstance(node, list):
        for value in node:
            yield from texts(value)


def compare_files(replay, oracle, directories):
    import yaml
    paths = [path for directory in directories for pattern in ("*.yml", "*.yaml", "*.rules") for path in sorted(pathlib.Path(directory).rglob(pattern)) if path.is_file()]
    steps, names, wanted = [], [], set(TEXTS)
    for path in paths:
        try:
            text = path.read_text()
        except UnicodeDecodeError:
            continue
        steps.append({"do": "check", "text": text})
        names.append(str(path))
        try:
            wanted.update(texts(yaml.safe_load(text)))
        except Exception:
            pass
    ours, theirs = play(replay, steps), play(oracle, steps)
    accepted = sum("rules" in their for their in theirs)
    bad = 0
    for name, our, their in zip(names, ours, theirs, strict=True):
        if ("problems" in our) != ("problems" in their) or ("rules" in our and our != their):
            bad += 1
            print(f"{name}\n  ours   {str(our)[:400]}\n  theirs {str(their)[:400]}")
    print(f"{len(names)} files, {accepted} accepted by Prometheus with {sum(their.get('rules', 0) for their in theirs)} alerts; {bad} files differ")

    labels = {"instance": "host:9100", "job": "node", "device": "sda", "mountpoint": "/", "name": "x"}
    steps = [{"do": "expand", "text": text, "labels": labels, "value": value} for text in sorted(wanted) for value in VALUES]
    refused = set()
    wrong = 0
    for step, our, their in zip(steps, play(replay, steps), play(oracle, steps), strict=True):
        if "refused" in our and "refused" not in their:
            refused.add((step["text"], our["refused"]))
        elif step["value"] == "1e21" and "humanizeDuration" in step["text"]:
            pass  # so many seconds do not fit into Go's integer, and Prometheus writes a negative time
        elif our.get("text") != their.get("text") or our.keys() != their.keys():
            wrong += 1
            if wrong <= 10:
                print(f"{step['text']!r} with {step['value']}\n  ours   {our}\n  theirs {their}")
    print(f"{len(wanted)} texts with {len(VALUES)} values each: {wrong} answers differ; {len(refused)} texts that only Netdata refuses")
    for text, why in sorted(refused):
        print(f"  {why}: {text[:150]!r}")
    return not bad and not wrong


def main():
    arguments = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    arguments.add_argument("replay")
    arguments.add_argument("oracle")
    commands = arguments.add_subparsers(dest="command", required=True)
    command = commands.add_parser("random")
    command.add_argument("--scripts", type=int, default=200)
    command.add_argument("--seed", type=int, default=1)
    command = commands.add_parser("files")
    command.add_argument("directories", nargs="+")
    given = arguments.parse_args()
    good = compare_random(given.replay, given.oracle, given.scripts, given.seed) if given.command == "random" else compare_files(given.replay, given.oracle, given.directories)
    sys.exit(not good)


if __name__ == "__main__":
    main()
