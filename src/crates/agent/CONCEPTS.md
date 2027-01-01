# Concepts of the agent

What the words in the code mean, and how a metric lives. The map of the crates is in [ARCHITECTURE.md](ARCHITECTURE.md).

## Storage

**Tier.** A store of samples at one resolution (trait `nd_storage::Tier`). Tier 0 has the samples as collected; each higher
tier has fewer, larger points (sum, min, max, count, anomalies). A host has a list of `nd_model::HostTier`: the engine, and
how many samples of tier 0 make one point (`grouping`). The factors of the configuration multiply from tier to tier
(`groupings` in `netdatad/src/parts/storage.rs`). The list belongs to the host because hosts can differ: a child with a memory
mode has a memory tier 0, and can still have higher tiers on disk.

The points of higher tiers are made while collecting (`TierCollection` in `model/src/collect/store.rs`), not later from the
files. When a dimension starts, a higher tier can be filled from the lower ones: `[db] dbengine tier backfill`.

**Which tier answers.** Three rules, because the three users want different things:

| Who | Rule | Code |
|---|---|---|
| Dashboard and API data queries | The tier with the fewest points that still has half a point for each row; if none has, the finest. Other tiers fill what this one lacks at both ends. | `best_tier`, `build` in `query/src/plan.rs` |
| PromQL, and so the alerts of `alerts.d` | The finest tier that has a time serves it. A query whose result stays right with larger steps may use the coarsest tier that is fine enough. | `finest`, `coarsen` in `dbengine/src/engine/series/plan.rs` |
| Lookups of the alerts of `health.d` | Always tier 0: an alert must not change its meaning with the age of the data. | `tier0` in `query/src/lookup.rs` |

**A clock that was set back.** Only the model decides it (`was_set_back` in `model/src/collect.rs`): what a chart has
stored is more than a minute ahead of our clock, and at least a minute after the sample that comes now. Then the chart starts
again at the new time and tells all its tiers (`Collector::restart_at`). What is stored keeps its times. With less, the chart
waits until the times pass what it has.

**Page.** The samples of one metric in one tier, one after the other, in one encoding (`dbengine::page::Page`).

```text
Collector::store                   hot page, one for each metric and tier     engine/collect.rs
      | full, or flushed
      v
Live.closed, Queue                 complete, only in memory                   engine/live.rs, queue.rs
      | an extent of many pages: built by DBENGINE-C*, written by DBENGINE-W<tier>
      v
datafile + journal v1              readers find it on disk from now on        engine/writer.rs
      | the datafile is full
      v
journal v2                         an index of the whole file                 engine/writer.rs
      | over the limit of time or size: the oldest file is deleted
      v
gone                               `Notifier` tells the contexts              engine/notifier.rs
```

A shared page never changes: a hot page that a reader holds is copied before the next sample goes in. So readers do not lock.
Collection waits for a slow disk only for a moment. After that the oldest pages in memory are dropped and counted, and the log
says why (`engine/queue.rs`).

**Retention.** The first and the last time for which there are samples (`nd_storage::Retention`). Three places know it:

1. The engine **computes** it. For each metric and tier, `State` in `dbengine/src/engine/live.rs` joins what is on disk with
   what is in memory. `Metric::retention` asks for it.
2. The contexts **keep** it. `Metric` in `contexts/src/metric.rs` has the span over all tiers, so that a list of contexts does
   not ask the engine for each metric. `Catalogue::tick` adds the metrics up to instances, contexts and hosts each second.
3. After a rotation the engine calls back, `Catalogue::rotated` marks what can have lost samples, and `Catalogue::work` asks
   the engine again, some time later and in the background.

So the engine is right at once, and the contexts a little later.

## Objects and identities

**Host, chart, dimension** are the live objects of `nd-model`: something collects them, or did a short time ago. **Context,
instance, metric** are the catalogue of `nd-contexts`: all that has samples, live or not. An instance is a chart, a metric is a
dimension, a context is a kind of chart, such as `disk.io`. Queries start from the catalogue, never from the charts.

**Identity.** Each chart and each dimension has a random UUID, stored in `netdata-meta.db`. Samples on disk have only the UUID
of their dimension. The object can go while the samples stay, so the identity must live longer than the object: a chart that
comes back under the same id must get the UUID it had, or its history is cut in two. The model asks for it with
`Hooks::known_chart` and `Hooks::known_dimension` when it defines something. The contexts answer (`OpenHost` in
`contexts/src/host.rs`): first from the metrics they list, then from `contexts/src/identities.rs`, which has the rows without
samples. A dimension is found only under the UUID of its own chart.

**Obsolete.** A chart that nobody collects any more (`ChartFlags`). It happens when its collector says so, when its host was
away longer than `cleanup obsolete charts after`, or when another child takes over the host. A chart that is only silent does
not become obsolete while its host is connected. `Chart::clean_up` in `model/src/chart/retire.rs` removes it later.

**Orphan.** A host that nobody collects now: its child is away. Its charts are still there.

**Archived.** A host without charts, whose samples can be queried. It becomes so after `cleanup orphan hosts after`
(`model/src/hosts/clean.rs`), and at the start each host of the database is archived until it connects. A metric is archived
when its dimension is gone and its samples are not.

**Removed.** Out of the index, for good. An object with the flag `REMOVED` never comes back; the same id gets a new object. An
engine with a list of hosts looks at the flag before it adds one, with its list locked: the host can be removed meanwhile. An
archived host is removed when it has no samples, or when it is ephemeral and was away for `cleanup ephemeral hosts after`.

**Hidden history.** Sometimes samples are on disk but the engine cannot show them: a tier did not open, or a file was set
aside because it seemed invalid (`Engine::hides_history`). "No samples" then does not prove that there are none. So `Retained`
in `netdatad/src/parts/storage.rs` says `keeps_rows`, and rows of metrics without samples are not deleted from the database:
with the row gone, the UUID would be lost, and with it the samples.

## The life of a metric that is no longer collected

```text
collected
   | its chart becomes obsolete, or its dimension is deleted: removed after `cleanup obsolete charts after`
   | its host is archived: removed at once
   v
chart and dimension leave the model                                            model/src/chart/retire.rs
   | the last hot page is closed, then the hook `dimension_removed`
   v
archived metric: found by queries, not collected                               contexts/src/metric.rs
   | rotation deletes its last samples in the last tier that has some
   | `Catalogue::rotated`, then `work` finds no retention
   v
gone from the catalogue (`Metric::is_gone`)                                    contexts/src/context.rs
   | `Backend::delete_metric`, unless `keeps_rows`                             netdatad/src/parts/contexts.rs
   v
the writer asks the engines once more, then deletes the row of the dimension   metadata/, netdatad/src/parts/metadata/
   | with the last dimension go the chart and its labels
   v
the identity is forgotten: if the metric comes back, it is a new one
```

- While it is in the catalogue it can come back, and it continues its own history with the UUID it had.
- From then on it has no samples to continue, and it may get a new UUID. The contexts still remember the old one
  (`Backend::keeps_identities`) when history can be hidden, or when no tier is on disk.
- In the memory modes the samples go with the dimension, so the row is to be deleted at once. The writer still keeps it if a
  tier on disk has samples of it.
- `metadata/src/maintenance.rs` sweeps the tables now and then, for what a crash left behind.
- A metric whose collector is silent while the chart exists stays in the first state. It can lose all its samples by rotation
  and still stay in the model and in the catalogue, because it can get a new sample at any time.

## Glossary

| Word | Meaning |
|---|---|
| alerts | In names of crates and modules: the PromQL rules of `alerts.d` (`nd-alerts`). |
| claim | The bond of this agent with a space in Netdata Cloud (`nd-cloud`). |
| context, instance, metric | A kind of chart, one chart of that kind, one dimension of it, as the catalogue lists them. |
| definer | The plugin connection that defined a chart last. Only its end makes the chart obsolete (`ingest/src/definers.rs`). |
| DynCfg | Dynamic configuration: settings that are changed from the dashboard while the daemon runs (`nd-dyncfg`). |
| extent | A block of several pages that is compressed and written to a datafile as one unit. |
| job object | Windows: a group of processes that ends together. Each child of the daemon has one. |
| performance counters | Windows: the numbers that the system and server roles publish, in objects with instances (`nd-perfdata`). |
| Function | A named request that a plugin or the daemon answers live, such as the list of processes. |
| health | The alerts of `health.d` (`nd-health`). |
| hook | A method of `nd_model::Hooks`: the model tells the engines what happened. |
| hop | One step of a sample from daemon to daemon. The host of this daemon has 0, a child 1. |
| manifest | The list of Functions of a node, for Cloud (`nd-functions`). |
| ML | Machine learning: the models that mark samples as anomalies (`nd-ml`). |
| parent, child | A child sends its metrics to a parent. The parent stores them. |
| part | An engine as the daemon starts and stops it: a module of `netdatad/src/parts`. |
| replication | A child sends its parent the history that the parent lacks, before live samples. |
| rotation | The database deletes its oldest datafile, because it is over its limit of time or size. |
| session | One connection of a plugin, a child, a parent or Cloud, and what is known only as long as it lasts. |
| slot | A place on a host, chart or dimension where one engine keeps its own data (`model/src/slots.rs`). |
| step | A stage of the shutdown (`Step` in `netdatad/src/shutdown.rs`). |
| transition | A change of the status of an alert. Each has a UUID, by which Cloud and the API find it. |
| turn | The right of a request to be served next, where many wait: heavy web requests, replication. |
| vnode | Virtual node: a host that a plugin of this daemon defines and collects, such as a network device. |
