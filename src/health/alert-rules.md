# PromQL Alert Rules

The Netdata Agent can run alert rules that are written in PromQL. A rule file for Prometheus works without changes. Netdata adds fields for warning and critical levels, missing data, notifications and exceptions.

These rules run together with the [alerts of `health.d`](/src/health/REFERENCE.md). They use a different format and a different directory, `alerts.d`. You do not have to change your alerts of `health.d`.

| Use `alerts.d` when                                                    | Use `health.d` when                                                                |
|------------------------------------------------------------------------|------------------------------------------------------------------------------------|
| You know PromQL, or have rule files for Prometheus                     | You want to change an alert that comes with Netdata                                |
| One alert is about more than one chart, or more than one node          | The alert needs a limit that a collector sets, such as the number of CPUs          |
| You want to know what a limit would have done during the last days     | The alert uses the anomaly rate                                                    |

The Agent must have PromQL. If `http://NODE:19999/api/v1/rules` gives the status 404, the Agent does not have it.

## Create an Alert

1. Go to the [Netdata config directory](/docs/netdata-agent/configuration/README.md) and create a file:

   ```bash
   sudo ./edit-config alerts.d/disks.yaml
   ```

2. Write a rule:

   ```yaml
   groups:
     - name: disks
       interval: 10s
       rules:
         - alert: disk_almost_full
           expr: |
             100 * sum by (netdata_host_id, netdata_host_name, mount_point) (disk_space{netdata_dimension_id="used"})
                 / sum by (netdata_host_id, netdata_host_name, mount_point) (disk_space{netdata_dimension_id=~"used|avail"})
           unit: "%"
           warning: {above: 90, clear: 80}
           critical: {above: 98, clear: 90}
           for: 1m
           keep_firing_for: 15m
           notify: sysadmin
           annotations:
             summary: Disk {{ $labels.mount_point }} is almost full
             description: "{{ $value | humanize }}% of {{ $labels.mount_point }} on {{ $labels.netdata_host_name }} is used."
   ```

3. Load the file:

   ```bash
   sudo netdatacli reload-alerts
   ```

   The command shows the file, the line and the cause of each problem. If a file has a problem, the Agent continues to use the last correct version of that file. The other files are not affected.

This rule makes one alert for each disk of each node:

| The disk                              | The alert                                                          |
|---------------------------------------|--------------------------------------------------------------------|
| is above 90% for 1 minute             | WARNING                                                            |
| goes above 98% for 1 minute           | CRITICAL. It is the same alert                                     |
| goes down to 85%                      | WARNING, because CRITICAL ends at 90%                              |
| goes down to 80% and stays there      | CLEAR after 15 minutes                                             |
| goes above 80% during the 15 minutes  | stays WARNING. No notification is sent                             |

The Agent reads all files in `alerts.d` whose names end with `.yaml` or `.yml`, also in subdirectories. It starts to run the rules one minute after it starts, because the collectors need time to get their first values.

## Write the Query

See the [PromQL API](/src/web/api/promql/README.md) for the names of metrics and labels. In short:

- The name of a metric is its context, with `_` for each `.`. For example, the context `disk.space` is `disk_space`.
- Each dimension is a time series. Select it with the label `netdata_dimension_id`.
- To test a query, open `http://NODE:19999/api/v1/query?query=...`.

**Each result of the query is one alert.** The labels of the result identify it. Use `by (...)` to choose what one alert is about:

| Query                                               | Alerts                                           |
|-----------------------------------------------------|--------------------------------------------------|
| `sum by (netdata_host_id, netdata_host_name) (...)` | one for each node                                |
| `sum by (netdata_host_id, netdata_host_name, device) (...)` | one for each device of each node         |
| `sum(...)`                                          | one for all nodes together                       |

Do not use a metric without `by (...)`. The result then has all labels of the chart and of the node. If one of them changes, the alert ends and a new one starts.

Keep `netdata_host_id` in the result. The Agent uses it to find the node of the alert. Two nodes can have the same name, but not the same id. An alert without a node belongs to the Agent that runs the rule.

On a Parent, a query reads all nodes that send their data to it.

## Fields of a Rule

These fields are the same as in Prometheus:

| Field             | Meaning                                                                                              |
|-------------------|------------------------------------------------------------------------------------------------------|
| `alert`           | The name of the alert. An alert of `health.d` that is in use cannot have the same name.              |
| `expr`            | The query.                                                                                           |
| `for`             | The condition must be true for this time before the alert is raised. Until then the alert is pending. |
| `keep_firing_for` | The alert stays raised for this time after the condition ends.                                       |
| `labels`          | Labels to add to the alert. Netdata shows `class`, `type` and `component` in its lists.              |
| `annotations`     | `summary` is the title of the alert. `description` explains it.                                      |

Netdata adds these fields:

| Field          | Meaning                                                                                                    | Default              |
|----------------|------------------------------------------------------------------------------------------------------------|----------------------|
| `warning`      | When the alert is WARNING. See [Levels](#levels).                                                          | no such level        |
| `critical`     | When the alert is CRITICAL.                                                                                | no such level        |
| `when`         | A second query. The alert is raised only while this query has a result that is not 0.                      | always               |
| `no_data`      | What occurs when the data stops. See [Missing Data](#missing-data).                                        | `keep`               |
| `unit`         | The unit of the value.                                                                                     | none                 |
| `notify`       | The roles that get the notifications, with spaces between them. `silent`: nobody.                          | the default role     |
| `notify_clear` | `false`: no notification when the alert ends.                                                              | `true`               |
| `every`        | How often the query runs.                                                                                  | the group's `interval` |
| `enabled`      | `false`: the rule does not run.                                                                            | `true`               |

A group has the fields `name`, `interval`, `rules`, `labels`, `limit` and `query_offset`, as in Prometheus. The default `interval` is one minute.

Texts can use `{{ $value }}` and `{{ $labels.NAME }}`, the functions `humanize`, `humanize1024`, `humanizeDuration`, `humanizePercentage`, `printf`, `toUpper` and `toLower`, and `if` and `with`.

### Levels

A level has one limit: `above`, `at_least`, `below` or `at_most`. It can also have `clear`, the value at which the level ends. Without `clear`, the level ends when the limit is not exceeded.

```yaml
warning: {above: 90, clear: 80}
critical: {above: 98, clear: 90}
```

A level can have its own condition. This example makes the alert critical only when less than 5 GiB are available:

```yaml
critical:
  above: 98
  clear: 90
  when: sum by (netdata_host_id, netdata_host_name, mount_point) (disk_space{netdata_dimension_id="avail"}) < 5
```

The labels in the result of `when` select the alerts that it is for. Thus, use the same `by (...)` as in `expr`, or fewer labels.

Do not put a condition into `expr` when the rule has levels. While `expr` has no result, Netdata cannot know if all is well or if the data is missing. The Agent refuses such a rule and tells you what to write:

| Not this                    | But this                                                      |
|-----------------------------|---------------------------------------------------------------|
| `expr: usage > 90`          | `expr: usage` and `warning: {above: 90}`                      |
| `expr: errors and busy > 5` | `expr: errors` and `when: busy > 5`                           |
| `expr: count(up == 0)`      | `expr: sum(up == bool 0)` and `warning: {above: 0}`           |

### Rules Without Levels

A rule without `warning` and `critical` operates as in Prometheus. Each result of `expr` is a raised alert, and the alert ends when the result is gone. The alert is CRITICAL if it has the label `severity: critical`. If not, it is WARNING.

```yaml
groups:
  - name: nodes
    rules:
      - alert: NodeHighLoad
        expr: max by (netdata_host_id, netdata_host_name) (system_load{netdata_dimension_id="load15"}) > 20
        for: 5m
        labels:
          severity: critical
        annotations:
          summary: High load on {{ $labels.netdata_host_name }}
```

The Agent reads recording rules (`record`) and checks them, but does not run them.

### Missing Data

Data can stop because a node is offline, or because a collector has a problem. By default, an alert with levels keeps its level. Netdata shows since when there is no data and sends no notification.

| `no_data`         | When the data stops                                                              |
|-------------------|----------------------------------------------------------------------------------|
| `keep`            | The alert keeps its level.                                                       |
| `clear`           | The alert ends, as if the value were good.                                       |
| `{critical: 10m}` | The alert is CRITICAL after 10 minutes without data. `warning` is also possible. |

Data counts as missing after two collection intervals and 30 seconds without a new value. The times of `no_data` start then.

If the source of the data is gone but its node is online, for example an unmounted disk, the alert ends after five minutes.

To get an alert when a metric does not exist at all, use `absent()` in a rule without levels. Give it a `for` of some minutes:

```yaml
- alert: NoWebServerData
  expr: absent(nginx_requests)
  for: 5m
```

## Exceptions

An override changes some fields of a rule and leaves the rule as it is. Use it for the rules of other files, and for limits that are different for some disks or nodes. Write overrides in any file of `alerts.d`:

```yaml
overrides:
  # all alerts with this name
  - alert: disk_almost_full
    for: 5m
    notify: sysadmin dba

  # only the alerts that have these labels
  - alert: disk_almost_full
    labels: {mount_point: /mnt/backup}
    warning: {above: 97, clear: 95}
    critical: off

  - alert: disk_almost_full
    labels: {netdata_host_name: test-server}
    enabled: false
```

An override can have `enabled`, `warning`, `critical`, `no_data`, `for`, `keep_firing_for`, `notify` and `notify_clear`. Write only the fields that change. An override with labels adds to the one without labels: in this example, `/mnt/backup` also has `for: 5m`. If more than one override with labels is for an alert, the first one is used.

A level of an override can become wrong when the rule changes, for example when its `clear` value is above the new limit. Netdata then does not use this level, and writes the cause to the log. It continues to use all other fields of the override. If your override sets all levels that the rule has to `off`, the alert is disabled.

## Change Alerts on the Dashboard

Go to **Space Settings → Configurations → Alerts**. You can change the levels, times, notifications and exceptions of each alert, disable it, and add new alerts.

- Netdata stores only the fields that you change. All other fields continue to follow the file.
- **Test** runs the rule on the stored data of up to 7 days. It tells you how many times the alert is raised with your change, and how many times without it. Nothing is changed.
- **Remove** deletes your change. An alert of a file then has the values of its file again.
- A change does not write to your files.
- If the name of an alert is too long for a file name, you can change the alert only in its file. The dashboard then shows that Netdata could not write to the configuration storage, and nothing is changed.

If more than one place sets the same field, the order is:

1. an exception for some labels on the dashboard
2. an override with labels in a file
3. a change on the dashboard for all alerts of the rule
4. an override without labels in a file
5. the rule

## Notifications

The alerts use [the same notification methods](/src/health/notifications/README.md) and the same roles as the alerts of `health.d`. Netdata sends a notification when the level changes. It does not send again when the Agent restarts, with these exceptions:

- If the Agent crashes while it sends a notification, it sends this notification again after the start.
- If the disk does not work, Netdata continues to send notifications, but cannot store what it sent. If the Agent then stops, it can send a notification again. If the alert ended in the meantime, there is no CLEAR notification.

If the notification script cannot start, Netdata tries again after some seconds, and then at least one time each minute.

You can [silence or disable the alerts](/src/web/api/health/README.md#health-management-api) with the same API. Two effects are different from the alerts of `health.d`:

- If an alert is still raised when a silence ends, Netdata sends its notification then.
- `DISABLE` with a selector silences these alerts, but does not stop them. `DISABLE ALL` stops them.

## See the Alerts

The alerts are in the **Alerts** tab of the dashboard together with all other alerts, and in `/api/v3/alerts` and `/api/v3/alert_transitions`. They are not in `/api/v1/alarms`.

The Agent also has the two addresses that Prometheus has for alerts. A tool that can read the rules and alerts of Prometheus can use them:

| Address          | Contents                                                                                   |
|------------------|--------------------------------------------------------------------------------------------|
| `/api/v1/rules`  | All rules with their state, the last error and their alerts                                |
| `/api/v1/alerts` | All pending and raised alerts, with all labels and the time since when there is no data    |

### In Netdata Cloud

Nodes that are connected to Netdata Cloud send these alerts there. Some information looks different, because Netdata Cloud was made for the alerts of `health.d`:

- An alert about more than one node belongs to the Agent that runs the rule.
- That the data is missing is only in the description of the alert.
- If you delete a rule, its raised alerts end as recovered. The description tells the cause.
- The configuration of the alert shows the PromQL query in the field for the calculation.

## Troubleshooting

| Problem                                          | What to do                                                                                                                       |
|--------------------------------------------------|----------------------------------------------------------------------------------------------------------------------------------|
| The alert is not there                           | Run `sudo netdatacli reload-alerts` and read its output. Then look for `lastError` of the rule in `/api/v1/rules`.               |
| "health.d has an alert with this name"           | Give your rule a different name, or disable the other alert.                          |
| The alert is not raised, and the rule is correct | Run its query with `/api/v1/query`. No result means that a metric or a label has a different name.                               |
| One alert for all nodes                          | Add `netdata_host_id, netdata_host_name` to `by (...)`.                                                                          |
| `when` has no effect, and the rule has an error  | Its result has a label that the alerts do not have. Remove the label from its `by (...)`.                                        |

## Related Documentation

- [PromQL API](/src/web/api/promql/README.md)
- [Alert Configuration Reference](/src/health/REFERENCE.md) for the alerts of `health.d`
- [Agent Notifications Reference](/src/health/notifications/README.md)
