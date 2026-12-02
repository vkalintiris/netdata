# OpenTelemetry logs lab

The lab is a web page for the logs of the Netdata Agent's OpenTelemetry plugin. It uses the new operations of
the `otel-logs` Function: `rows`, `stats`, `fields`, `suggest` and `record`. The design is in the status
repository of this effort (`query/ui-design/design.md`). Nothing in the Agent's build refers to this directory.

A fake plugin in `src/fake/` answers the same operations from generated data, so you can build and test the
page without an agent. Where the fake and the real plugin differ, the fake follows the plugin: answers recorded
from the real plugin are in `fixtures/`.

## Run it

You need Node 24 and pnpm.

```sh
pnpm install
pnpm run dev            # the page, with the fake plugin
pnpm run check          # every check, one PASS or FAIL line each
```

### Against the fake plugin

`pnpm run dev` starts the page with the fake plugin when `OTEL_LOGS_LAB_AGENT` is not set. The fake makes
its data from a seed. The panel at the bottom of the page (development builds only) selects a scenario.
You can also set these address parameters:

| Parameter | Values | Effect |
|---|---|---|
| `fake` | `default`, `small`, `wide`, `slow`, `failing`, `busy`, `empty`, `drift`, `long`, `live`, `live-slow`, `old`, `unreadable-rows` | The data and the behaviour. `slow`: each part takes one second. `failing`: continuations fail. `busy`: each request is busy twice. `empty`: a node that never received logs. `drift`: every answer has an unknown member and `status.complete` as text. `long`: 95 days in which each file costs 2 ms of server time, so a 90-day count passes the 20-second rule. `live`: 6 hours of 4 services; `checkout` writes every 2 s, half of it warnings and errors. `live-slow`: the data of `live`, each answer taking 3 seconds: slower than live's 2-second pace. `old`: 3 services over 24 hours that end five weeks before now (a relative range is empty; the empty line offers the newest logs). `unreadable-rows`: the data of `small`, where the rows of one file (the second service, the hour before the newest) cannot be read: they leave every page, which then holds fewer rows than asked (even none) and names the file in a `source_failed` issue, and the walk goes on (R10). |
| `fail` | `http500`, `handler`, `unreachable`, `unauthorized`, `no_token`, `forbidden`, `timeout`, `not_json`, `bad_request` | With `fake=failing`: every call fails this way. `http500`: a 500 with a text body, retried by itself. `handler`: the plugin's own error (`{"error": "<text>", "status": 500}`), not retried. `unauthorized` and `no_token`: the agent's 412, with a token it does not accept and without a token. |
| `seed` | a number | Other data. |
| `fakenow` | milliseconds since the epoch | Freezes the fake's clock. The check lists use it. |
| `probe` | `1` | Shows the foundation's own slot contents, also where a feature fills the slot. |

Data sets: `default` has 36 services over 72 hours; `small` has 3 services over 6 hours; `wide` has 6 services
whose records have hundreds of attributes.

Records for walking `suggest` and `record` (every data set):

- `attributes.url.full`: some values are longer than 256 bytes, and many of them have the same first 256
  bytes, so `suggest` lists them cut.
- `attributes.geo.city`: names with upper-case and non-ASCII letters (`ÅLESUND`, `Ünïcode-Größe`, `OSLO`).
- `attributes.lab.case`: the first six records of each hour of the first service.
- `attributes.url.full` also gives `stats` series and values cut at 256 bytes (R10): a chart by it, or its opened
  values, show entries marked cut.

  | Case | The record |
  |---|---|
  | `megabyte-body` | A body of about 1.5 MB: whole in the record panel, cut in the list. |
  | `unreadable` | Listed, but its record cannot be read: `record` answers with a `source_failed` issue. |
  | `json-body` | A body that is a JSON text of about 20 KB: nested objects, an array of 300 items, long strings. |
  | `formula-values` | Attribute values that start with `=`, `+`, `-` and `@` (`attributes.sheet.formula`, `attributes.phone`, `attributes.balance.delta`, `attributes.mention`), for the CSV rule of the download. |
  | `cut-record` | The body of `megabyte-body`; `record` answers it cut at one length with its full size in `record.cut`, as the plugin answers a record whose answer would pass 8 MiB (R11). |
  | `too-large` | `record` answers `{"issues": [{"kind": "too_large", "bytes": …}]}` (R11). |

- In `default`, a value completion over the whole range arrives in about 9 parts of 250 ms each.

### Against an agent

```sh
echo "<bearer token>" > .agent-token
OTEL_LOGS_LAB_AGENT=http://127.0.0.1:19999 pnpm run dev
```

The development server forwards `/api` to the agent and adds the token as a bearer token. It reads the token
file on each request, so a new token applies without a restart. `OTEL_LOGS_LAB_TOKEN_FILE` sets another file
(an absolute path, or a path relative to this directory). `.agent-token` is not tracked. The page sends no
request to any other host.

- The agent answers 412 both without a token and with a token it does not accept (tokens last a few hours).
  The development server's `x-lab-token` header tells the two apart, and the page says which.
- When an agent answers, the development panel is not shown (the page's connection line says drift).
- The agent's data may be older than "now": open an absolute range (`range=<after>-<before>` in seconds).
- `node scripts/record-fixtures.mjs <qd|qp> <agent URL> <token file>` records the fixtures again from the
  test agents (`fixtures/README.md`).

## Checks

| Script | What it does |
|---|---|
| `pnpm run typecheck` | TypeScript, strict. |
| `pnpm run lint` | ESLint, no warnings allowed. |
| `pnpm run test` | Vitest tests (`src/**/*.test.ts` and `*.test.tsx`; components run in jsdom). |
| `pnpm run build` | The production build into `dist/`. |
| `pnpm run check` | All of the above. Logs go to `test-results/check/`. |

There are no automated browser tests. What needs a browser is in check lists in `checks/`. They are
walked through Claude in Chrome. `/checks/narrow.html?width=700&url=…` (development server only) shows the
lab in a frame of a given width, for the narrow layout.

## Directories

| Directory | Contents |
|---|---|
| `src/api/` | `wire.ts` (the types of the operations and the nanosecond helpers), `validate.ts` (checks answers against the types), `client.ts` (one function per operation, typed failures), `parts.ts` and `useParts.ts` (answers that arrive in parts), `suggest.ts` (`useSuggest`), `record.ts` (`useRecord`, `readRecord`). |
| `src/state/` | `address.ts` (the schema of the address), `store.ts` (the address as the page's state, and its hooks), `query.ts` (the query model), `actions.ts` (writes across owners). |
| `src/lib/` | `level.ts` (the derived level), `fieldpath.ts` (short names and levels of fields), `time.ts` (formatting, zones, calendar days). |
| `src/components/` | Shared pieces: `ValueMenu`, `Chip`, `LevelMark`, `FieldMark`, `TimeText`, and Radix wrappers in `ui/`. |
| `src/app/` | The frame of the page, its slots and their placeholders, the theme and the development panel. |
| `src/features/` | One directory per feature. Empty in the foundation. |
| `src/fake/` | The fake plugin and the middleware that serves it. |
| `checks/` | Check lists for the browser, one file per area. |
| `fixtures/` | Answers recorded from the real plugin (`fixtures/README.md`); `src/api/fixtures.test.ts` checks them. |

## How a feature joins the page

A feature lives in `src/features/<name>/`. It does not edit files outside that directory, except that it adds
its own check list `checks/<name>.md`. Its `index.ts` or
`index.tsx` exports `slots`, a list of `{ slot, order, Component }`. The frame finds every feature at build
time. A slot with no feature shows the foundation's placeholder.

| Slot | Region | Features that fill it |
|---|---|---|
| `bar` | The time controls: the first area of the one-row bar | `time` |
| `live` | The live control and its status: an area of its own in the bar | `live` |
| `tools` | Actions: buttons that open a dialog or a view over the list. On narrow windows they sit in one menu (⋯) | `download`, `similar`, saved searches, copy link |
| `query` | The query bar | `query` |
| `notice` | Page-level lines under the query bar: the connection, the empty state | `page` |
| `chart` | The chart | `chart` |
| `fields` | The fields panel (a drawer on narrow windows) | `fields` |
| `list` | The list | `list` |
| `listview` | A view over the list (`{ slot, order, Component, view }`). While `lv` names its `view`, it shows in place of the list; `openListView(view)` opens it, `openListView(null)` closes it. The views are `around` (the lines around a record) and `similar` (similar lines). | `record`, `similar` |
| `record` | The record panel (over the list on narrow windows); shown when `rec` is set | `record` |

| `services` | Services at a glance (design 3.11); replaces the chart, fields, list and record when `main=services` | `services` |

The frame owns `main` (`logs` or `services`) and its switch in the header, and `lv` (the open view over the
list).

- Under a view of the `listview` slot the list stays mounted, hidden: it is not painted, Tab does not reach
  it and screen readers do not read it (`visibility: hidden` and `inert`). So the store of loaded rows keeps
  its rows (the fields panel and similar lines read them while the view is open), and closing the view shows
  the list at the same row and pixel. The hidden list asks nothing by itself (it loads more only when it is
  scrolled); while live, live mode keeps adding new rows to it as it does to a shown list.
- A change of the search by the user (the conditions, the free text and its switches, the range, the order) or
  "Show logs" of a service closes the view over the list (`endingListViews` in `src/state/address.ts`).
- While a record is open, the notice area keeps the tallest height it had, so that a notice that goes does not
  move the record.

- Each region (`bar`, `query`, `notice`, `chart`, `fields`, `list`, `record`, `services`) is a focus target
  with a name: `focusRegion(name)` (`src/state/frame.ts`) moves the focus there and returns `false` when the
  region is not on the page.
- The fields drawer of narrow windows: `toggleFieldsDrawer()`, `openFieldsDrawer(open)`, `useFieldsDrawer()`.
- The colours: `light`, `dark`, or `system` (follow the system); the header's button cycles through them, and
  `setThemeChoice(choice)` (`src/app/theme.ts`) sets one. A change reaches the page's other open tabs (the
  `storage` event).
- The notice about an address that could not be read stays until the user dismisses it
  (`addressStore().dismissProblems()`) or Back and Forward read another address.
- `DialogContent` takes `size="wide"` for tables and patterns.
- The page never scrolls as a whole: `html`, `body`, the root and the frame clip, and only the regions
  scroll. Use `scrollIntoRegion(el, 'nearest' | 'center')` (`src/lib/scroll.ts`) to bring a row into view;
  it moves only the nearest scrolling ancestor.
- The bar is one row of fixed height with fixed areas (`bar`, `live`, `tools`). An area never wraps: what does
  not fit is cut, never pushed to a second row.
  - A long label in an area uses `Truncate` (`src/components/Truncate.tsx`): an ellipsis, and the whole text
    in a tooltip only when it is cut. A field name uses `<Truncate text from="start" />`: its tail after "…",
    whole segments when the last one fits (`cutFront`), the whole name for screen readers; `tip={false}`
    where the control around it already shows the whole path on hover. Alone, a cut label is a Tab stop with the whole text as its name.
    Inside a control (a button, an option) use `<Truncate text inControl />`: no Tab stop and no name of its
    own, only the whole text on hover. `useIsCut(ref, text)` says whether an element's text is cut.
  - A confirmation ("Link copied") uses `notify(message)` (`src/state/announce.ts`): a toast over the page,
    said politely to screen readers. It never adds inline text that takes room.
  - An explanation that must not take room uses `Info` (`src/components/Info.tsx`): a small "i" that opens
    it, reachable with Tab.
  - On narrow windows (`useNarrow()`, `src/state/frame.ts`) the bar stays one row. The time control is
    first, the live area should show its state as a dot, and the tools sit in one menu.
- The fields panel and the record panel can be resized: drag the handle, or focus it and use the arrow
  keys (Shift for larger steps), Home and End. The widths are kept in this browser: `usePanelWidth(panel)`
  and `PANEL_BOUNDS` (fields 200 to 640 px, record 320 to 1,100 px and at most 70% of the main area).
- The colours control is an icon button apart from the views switch. Its words show on hover and for
  screen readers.

### The `rows` operation as the plugin answers it (R4)

- Rows are in page order: newest first for a backward page, oldest first for a forward page.
- An anchor is a place in the order of rows; `inclusive` defaults to false.
  - `{ time: t }`: backward takes `< t`, forward `>= t`. With `inclusive`, backward takes `<= t`, forward
    `> t`.
  - A backward and a forward page from one time anchor with the same `inclusive` split the rows exactly.
    From one `{ id }` anchor they do when `inclusive` is set on one of the two.
  - An `{ id }` anchor whose file is gone still holds its place; the answer carries the issue `anchor_gone`.
- `next` is opaque. To continue any operation, send the same request with the answer's `next` and change
  nothing else: keep the anchor, and never read or build `next`'s members. `useParts` and the stats
  coordinator do this; `validate.ts` checks only that `next` is an object with `v`.
- A page can hold fewer rows than `limit`, even none, and still not be complete (R10): the rows of a file
  whose rows could not be read leave the page, `next` points past them, and the page carries a
  `source_failed` issue whose detail names the file ("`<file>`: cannot read its rows: …"). Every page that
  lost rows of it names it, so one question may name it several times; `mergeIssues` counts such a file
  once (by the first file a page names, at the most files a page named with it). Only `status.complete` (no
  `next`) ends a walk; nothing compares `next` with the last row or reads a short page as the end. The
  runner, the list's feeders, live's polls, the view around a record, similar lines' sample, the newest
  record and the download all walk by `next` and the runner's target.
- A row carries `id`, `t`, `t_source` (`record` or `observed`), `resource`, `scope`, `level` and `fields`
  always. `severity_text`, `severity_number` (text, as stored), `event_name`, `body`, `trace_id`, `span_id`,
  `flags` (left out when 0), `observed` and `cut` are present only when the record has them.
- Resources are pairs with keys without the `resource.attributes.` prefix. Scopes are `{ name, version,
  attributes }`: the wire's `null` name or version reaches the page as `''`. The client and `rowsSpec`
  convert it (`scopeOf` in `wire.ts`).
- The fake follows all of this. Its ids are `<t>.<service>.<rank>` where the plugin's are
  `<t>:<file stem>:<rank>`; the page treats ids as opaque, so this does not matter. Its "file gone" is an
  id naming a service it does not have, or an hour with no records.

### The `suggest` and `record` operations as the plugin answers them (R6)

- `useSuggest(request)` (`src/api/suggest.ts`) completes a field's values; `null` asks nothing. A changed
  request (another term) is a new question. It gives a `SuggestView`:
  - `values`: `{ value, cut }[]`, each value once, values of newer files first, at most `limit`;
  - `cut: true`: the entry is only the first 256 bytes of longer values. Never put it in an `in`
    condition; offer it as text for `contains`, or not at all;
  - `searching`: more parts are being asked now (older files are still searched); `hasMore`: there is a
    continuation (`searching`, or waiting for `continue()`);
  - `completeFrom`: the list holds every value of the files from this time on (seconds); the window's start
    when complete; `null` before the first part;
  - `full`: more values match than the list holds, for the whole window; asking further changes nothing:
    say "more values match; type more";
  - `refused: 'no_completion'` for `trace_id` and `span_id`: nothing is asked (the plugin refuses them);
  - `state`, `issues`, `stop`, `continue`, `retry`. A part stopped by the plugin's deadline (250 ms) has a
    `budget` issue: this is the normal walk, so it is never in `issues`. `remote_unavailable` is.
- A suggested value may come from a record just outside the window: the plugin reads whole files. `level` is
  the fixed list (with `unknown`), answered without reading files.
- `useRecord(id)` (`src/api/record.ts`) gives `idle`, `loading`, `busy`, `retrying`, `found` (`row`,
  `resource`, `scope`), `gone`, `unreadable` (`issues`, `retry()`), `too_large` (`bytes`) or `failed`
  (`message`, `retry()`). `readRecord(transport, request, opts)` is the same call outside React; it resolves
  to `found`, `gone`, `unreadable`, `too_large` or `failed`.
  - `unreadable` is not `gone`: the file exists and cannot be read now. Say why (`unreadableWords(issues)`,
    `src/lib/coverage.ts`) and offer Retry.
  - `too_large` (`bytes`; R11): the record takes more than an answer may, even with every value cut. A retry
    gives the same: say so with the size, and offer no Retry.
  - The row is whole (its `resource` and `scope` are 0), unless its answer would pass 8 MiB (R11): then every
    value (the record's, its resource's and its scope's) is cut at one length and `row.cut` names each with
    its full length (`resource.attributes.<k>`, `scope.name`, …). `record` is the last source: show such a
    value as cut with its full size, offer no "load whole" and no action that needs the whole value, and
    mark the OTLP JSON and its copy as not whole. A body can be megabytes: do not copy, stringify or lay out
    all of it at once.
- The fake follows all of this. Its `suggest` reads 300 files per call before its "deadline"; its "file
  gone" for `record` is an id of a service it does not have, an hour without records, or a rank its hour
  does not hold. A corrupt or remote-only file, and a record marked `unreadable`, answer with issues.

### The address parameters and their owners

A feature writes only its own parameters, with `useOwnParams(owner)`. It reads any parameter with
`useAddress()`. A change of the range, the conditions or the text adds a step to the browser's history. Any
other change replaces the current step, except opening:

- `rec`, `around` and `lv` open something the user navigates to (`OPENING_PARAMS` in `src/state/store.ts`).
- Opening one when it was empty adds a step. Changing it while it is open (moving between records)
  replaces the step.
- Closing it goes back in the history when the step on top is the one that opened it. The changes made
  meanwhile, which all replaced that step, are kept. Otherwise closing replaces the step.
- So Back closes a record, the "around" view or a view over the list, and nothing the user did is skipped.

| Owner | Parameters |
|---|---|
| `frame` | `main` (`logs` or `services`), `lv` (the open view over the list, or none) |
| `time` | `range` (`15m`, `2d`, or `<after>-<before>` in seconds), `zone` (`local` or `utc`) |
| `live` | `paused` |
| `query` | `w` (conditions, repeated), `q` (free text), `qs` (`body` or `all`), `qm` (`contains` or `equals`) |
| `chart` | `by` (the chart's field), `byn` (how many of its values get series: `8`, `16` or `32`) |
| `fields` | `pin`, `open` |
| `list` | `view`, `cols`, `order`, `anchor` (a row id, or `t:<nanoseconds>`) |
| `record` | `rec`, `around` (`<source key>:<record id>`; below) |
| `services` | `ss` (`volume`, `name`, `errors` or `errorShare`), `sd` (`desc` or `asc`), `sq` (the search), `sx` (expanded rows; "no service name" is `null`) |
| `lab` | `fake`, `fail`, `seed`, `fakenow`, `probe` |

When a feature must change another feature's parameter, it calls a function in `src/state/actions.ts`, for
example `openRecord(id)`. The value menu writes `pin`, `open` and `cols` for the fields panel and the list.

`around` is `<source key>:<record id>`: the view around record `<record id>` with the lines of one source.
The source keys are `k8s.pod.name`, `container.id`, `service.instance.id`, `host.name` and `service`. They
hold no `:`, so the id (which may) is the rest. `aroundParam(source, id)` builds it.

### The shared pieces every feature uses

- `useParts(spec, request)` for `rows`; `useSuggest(request)` for `suggest`; `useRecord(id)` for `record`;
  the stats coordinator for `stats`; the shared field names for `fields`. Do not call these operations another way. The 20-second rule counts `status.took_ms`, or the call's duration when an answer
  lacks it.
- `useQuery()` for the query of the current question. Its window is fixed per question. With `fakenow` set,
  relative ranges end at that frozen moment.
- `useQueryModel()` to change conditions and text. At most one condition per key and family; the five
  families are `in`/`not_in`, `contains`, `regex`, `gt`/`gte`, `lt`/`lte`. The plugin refuses a second
  condition of a family on a key (`repeated_condition`), and so does the fake. In `src/state/query.ts`:
  - `placeCondition(where, next, editing?)` never replaces another condition silently. It gives
    `{ kind: 'placed', where }`, or `{ kind: 'clash', existing, index, family, edited }` when another
    condition holds the key and family (`edited` is `existing` under `next`'s operator, its values kept, for
    the query bar to open for editing). The same condition again is placed as a no-op. The model's
    `placeCondition(c, editing?)` writes only when placed.
  - `replaceCondition(where, next, editing?)` drops the other condition of the slot. It is for callers that
    mean to replace: the value menu's Include, Exclude, "Only this" and "This level and above" (also in the
    chart's legend), and `showServiceLogs`.
  - `combineConditions(base, extra)` adds conditions to others by family: `in` with `in` keeps the values in
    both, `not_in` with `not_in` the values of either, `in` with `not_in` the included values not excluded;
    two lower or two upper bounds keep the stricter (`level` by the order of the levels). It gives
    `{ kind: 'where', where }`, `{ kind: 'nothing', key }` when no record can match, or
    `{ kind: 'clash', key, family, message }`. `contains` with `contains` and `regex` with `regex` cannot be
    combined: extra conditions of those families are not supported.
- `ValueMenu` around every value shown (list, record, fields, legend).
- `Chip` for a condition, `LevelMark` for a record's level, `FieldMark` for a field's level, `TimeText` and
  `src/lib/time.ts` for times.
  - `Chip`'s `error` takes the refusal (`useMarks(...).refusals.get(encoding)`): the chip says what is wrong
    in plain words by the refusal's `code` (`refusalWords(code)`, `src/components/refusal.ts`), and the
    plugin's own message is behind an `Info` mark. A code it does not know reads "The agent refused this
    condition."
  - `<FieldMark path silent />` says nothing to screen readers, for an option or row whose name already
    says the level; without `silent` they hear the level's name.
- The Radix wrappers in `src/components/ui/` for menus, tooltips, popovers and dialogs.
- Values on the wire are strings everywhere; "no value" is `null`. A field's kinds come from `fields`.

### One `stats` request per question (`src/state/stats.ts`)

The chart, the fields panel and the services view ask `stats` only through the stats coordinator, never
with `useParts(statsSpec, …)`. Each `stats` request opens every file of its part, so their sections share
one request.

- The chart (or the services view) calls `useStatsTimeline({ step, origin, by })`. Each opened field calls
  `useStatsValues(key)`, one call per field. `null` asks nothing.
- `useStatsValues(key, also?)`: `also` adds conditions for that section only, as for timelines (the fields
  panel names the services that carry a field with `service.name` values under `<field> not_in [null]`).
- Each call returns a `SectionView` for that section alone. It has the fields of `useParts` (`state`, `data`,
  `coveredFraction`, `estimateMs`, `issues`, `hasMore`, `stop`, `continue`, `retry` and the rest), plus
  `question` and `sharedWith`.
  - Its `issues` are the request's, except that an `uncounted` issue goes only to its own section: the
    timeline (`section: 'timeline'`) or the values of its key (`section: 'values'`). A request whose only
    issues belong to other sections is `complete` for this one.
- Sections registered in the same render commit travel in one request, which is sent a microtask after the
  commit. A section registered within 100 ms of a request that has no answer yet joins it: that request is
  asked again with the union.
- Later, a section asks with a request of its own carrying only itself. Examples: a field opened afterwards,
  or a changed `by`, step or origin; so a new grid re-asks only the timeline.
- A changed question starts one new shared request with every section registered then.
- Closing a field stops showing it. A request that serves no registered section any more is aborted.
- `stop`, `continue` and `retry` act on the request that serves the section. They therefore stop or continue
  every section in `sharedWith`; the chart's Stop also stops the counts of the fields opened with it.
- The settled-parts cache works per request, as with `useParts`.
- A timeline under more conditions than the page's (the expanded chart of one service):
  `useStatsTimeline(timeline, also)` with `also` the extra conditions. Such sections go only in requests
  with the same extra conditions, under the same rules. Their answers are not published to the query bar.
  - The extra conditions are combined with the page's by `combineConditions`, so a request never has two
    conditions of one family on a key: under `level gte warn`, the errors column's `level gte error` asks
    `level gte error`; under `service.name in [a, b]`, an expanded `b` asks `service.name in [b]`.
  - When the combination matches nothing (an expanded service the page excludes), the section is answered
    on the page with zero, and nothing is asked.
  - Extra conditions of the `contains` or `regex` family on a key the page also filters with that family
    are not supported: in development `useStatsTimeline` throws; in production the section fails with those
    words.
- The question's total without a visible section: `useQuestionTotal()` gives `{ question, state, total,
  window, covered, done, issues }`. It rides on a registered timeline (the chart's); when none is registered,
  it adds a timeline of 48 buckets to the page's request. It never shows in `sharedWith`.
  - `issues` are those of the answers the total comes from, so a reader can say why it is incomplete.
    `uncounted` issues are left out: records a breakdown could not count are still in the total.
  - `useReadQuestionTotal()` reads the same total and registers nothing.
  - The same object is returned until the total changes. Every hook of the shared pieces keeps this rule
    for `useSyncExternalStore`, and `src/state/snapshots.test.tsx` checks it under strict mode.
- The coordinator publishes its failures to the outcome store under `stats` (`Outcome.failure`), so a failing
  chart counts as a failing part page-wide.
- Live mode refreshes the head: `coordinator.refreshHead(from, to, rangeSeconds)` (the coordinator is
  `useStatsCoordinator()`).
  - It asks every timeline again over `[from, to)`, `from` moved down to the start of its bucket: those of the
    page's question and those with extra conditions (the services view's errors column and expanded rows).
    Values are not asked: they are frozen while live.
  - When that request completes, the buckets at or after `from` are replaced, and buckets that end at or
    before `to − rangeSeconds` are dropped whole.
  - The timeline's `window` then says the range its total covers: from the first bucket kept (which may
    start before `to − rangeSeconds`) to `to`. Draw that first bucket as partial.
  - `head` on the `SectionView` gives `{ at, state }`: when the head was last replaced (page clock, ms) and
    the head request's state. A busy or failed head request keeps the old buckets.
  - A head request is never aborted by the next call. While any head request is still in flight,
    `refreshHead` asks nothing and returns `{ skipped: true, settled }`; otherwise `{ skipped: false,
    settled }`. `settled` resolves with `{ usedMs, matched }` (the longest server time) once the head
    requests in flight are answered, fail for good, or are dropped. `matched` (`HeadCount`: `records`,
    `from`, `to`) is what the head of the page's own question (no extra conditions) counted when it was
    answered whole, else `null`: live's rate is `records / (to − from)`, so it averages over the head,
    which reaches back over the minute of margin. A change of question drops them and forgets the slid
    window.
  - Live mode follows one rule for every request it sends: it waits for the answer, and the next comes
    `max(2 s, 5 × its server time)` later. In the list, a head count skipped because the one before is still
    in flight is not lost: the next one reaches back to where it would have started. Where no list is shown
    (the services view), each update waits for its head count's `settled`.
- Values are counted again, for one field or a few, with `coordinator.refreshValues(keys, window?)`:
  - `window` defaults to the range live mode slid to (`[to − rangeSeconds, to)` of the last `refreshHead`),
    else the question's window. Keys that are not registered are ignored.
  - One request carries the keys of one call, under the question's conditions. The question, the timelines
    and the other fields do not move.
  - The section keeps its counts until that request completes. Then its `data`, `window`, `covered`,
    `issues` and `state` are the new count's. `refresh` on the `SectionView` gives `{ window, at, state }`
    (`at`: when it completed, page clock; `null` while it runs). Stop, continue and retry act on it.
  - A newer refresh of a key replaces the older. A change of question, or closing the field, drops it.
  - The fields panel's "Refresh counts" while live: keep each opened field's `useStatsValues(key)`
    registered, call `refreshValues(openedKeys)`, and word the counts from `view.window` ("counts from 14:02
    to 14:08"). It needs no `addressStore().refresh()`, so the chart and the list do not jump.
- The development server counts the requests the fake receives: `GET /__fake/counts` (`?reset=1` zeroes
  the counters) gives `{ first, continued, aborted }` per operation; `aborted` counts the requests the page
  aborted before the answer.

### The `stats` operation as the plugin answers it (R5), and how it adds up

- A bucket is one slot of the grid within one call: `start` and `end` are the slot clipped to the call's
  covered part, so a slot two calls share arrives in two pieces. Slots with no match are left out.
- The merged timeline (`StatsAcc`, `SectionView<TimelineAnswer>.data`) adds pieces by slot,
  `floor((start − origin) / step)`, never by `start`. Each merged bucket spans its slot within the question's
  window; `count`, each `by` value, `uncounted` and `unlisted` are added; `by` is sorted by count, then by
  value, "no value" last; `uncounted` and `unlisted` are there only when above 0. Any split of the window into
  calls gives the same buckets.
- For a field of one value per record, a bucket's `by` (with `null`) plus `uncounted` plus `unlisted` make
  `count`, merged or not. A value listed in one call and unlisted in another stays in the sum: the page's
  "other" is `unlisted` plus the series it folds itself.
- The merged values of a key (`MergedValues`, `SectionView<MergedValues>.data`):
  - counted under the query without the key's own conditions; `matches` holds every such record, those of
    files that could not count the key included, so it is the M of "in N of M records";
  - `uncounted`: the part of `matches` whose values were not counted. For a field of one value per record,
    the values plus `null` plus `uncounted` make `matches` (unless `truncated`). The records that carry the
    field are `matches − null − uncounted` and at most `matches − null`;
  - `truncated` when any call had more than 1,000 values;
  - `countable: false` only when no call could count the key, with `distinct_at_least`;
  - `uncountableParts` (calls in which no file could count the key) and `distinctAtLeast` depend on how the
    window was split into calls. Say "the field has too many values in some files" from `uncounted > 0`, not
    from these.
- `uncounted` issues carry `section`. Their `records` add exactly over calls. Their `files` are per call (a
  file read by two calls is in both), so the page keeps the largest and words it "at least".
- `stats` has no `budget` issue: an incomplete answer is the normal walk, said by `complete` and `next`.
- The wire (R10) sends a timeline with `by` as `series` (the names once, `null` last) and buckets' `by` as
  `[position, count]`, and marks texts cut at 256 bytes by position (`timeline.cut`, a values entry's `cut`).
  The client turns every answer into the page's form at once (`statsFromWire` in `wire.ts`, through
  `pageShape` in `client.ts`): buckets' `by` by name, `cut` as the list of cut texts. So parts merge by
  name (positions differ between parts), and two parts that cut different long values to one text are one
  entry, cut when any part says so (`unionCut`). A test transport that answers from the fake directly calls
  `pageShape(op, body)`; `truth()` of the fake is already in the page's form, and `statsToWire(answer)`
  turns a scripted answer into the wire's.
- A cut text counts every value starting with it, so it is not a value of any record: never put it in an
  `in` condition. `ValueMenu`'s `cut` offers "Lines containing this text" (`contains`) instead; the chart's
  legend (`Series.cut`, named with "…"), the opened values of the fields panel and the services view use it.
- A values list is `truncated` also when it reached its byte budget (128 KiB a key).
- Refusals (R10): more than 64 conditions (`CONDITIONS_MAX`, `out_of_range` at `/query/where`; the query
  bar's builder stops at 64 and says so), and a timeline with `by` over more than 2,000 buckets
  (`BY_BUCKETS_MAX`, `out_of_range` at `/timeline/step`). The chart asks a multiple of its grid's step past
  2,000 buckets (`timelineStep`, `src/features/chart/grid.ts`: grouped bars of more than 83 days) and the
  services view whole hours (`servicesGrid`); a refusal of the step reads in words in the chart's line.
- The fake follows all of this. `fake=wide` has `attributes.shard`, with more than 200 values in every call,
  so a chart by it shows "values not listed". `attributes.user.id` has too many values to count in the busy
  services' files (`frontend`, `gateway`) and is counted elsewhere: its values are partial, with uncounted
  records. `attributes.request.id` is only in the busy services, where it cannot be counted.
- Like the plugin, the fake judges "not countable" over every file with a match; a file without the key counts
  all its records as "no value". So over all services `attributes.request.id` is counted (mostly "no value",
  with the busy services' records uncounted), and only under `service.name in [frontend]` it cannot be counted.

### The field names of the range (`src/state/fieldnames.ts`)

The query bar's name completion and the fields panel's "all fields" read one shared answer. Nobody calls
`fields` another way, except for the search by term below. On the plugin, every `fields` call that reaches
the present reads the not yet indexed records of every stream being written.

- The plugin walks the files in parts (on the day of `qd`: two parts of about 25 ms). A part stopped by its
  budget carries a `budget` issue: the normal walk, so `fieldsSpec` does not keep it (like `suggest`).
- `truncated` means fewer names are listed than matched (R11): `limit`, the answer's 8 MiB budget, or a name
  over 1,024 bytes, which is never listed (it can still be typed whole in a condition).
- Each part lists at most the limit (20,000) of the names of its own files, with its own `matched` and
  `truncated`. The merged answer holds the names of every part (24,927 on the day of `qd`, whose first part
  alone had 20,734), and `truncated` when any part was cut.
- The fake follows this: one `fields` call reads the newest 1,200 files of the window, the rest through
  `next` with a `budget` issue (three parts over `default`'s 72 hours).

- `useFieldNames(active)` returns a `FieldNamesView`:
  - `names`: each with `key`, `kinds`, `class`, `services`, plus `short` and `level`;
  - `services`, `matched`, `truncated`;
  - the part state (`state`, `parts`, `coveredFraction`, `issues`, `stop`, `continue`, `retry`);
  - `search(term, limit = 50)`.
- One `fields` request is sent per window, tenant and service conditions. It has no `term` and a limit of
  20,000. Its `where` holds only `in`/`not_in` on `resource.attributes.service.name` and
  `resource.attributes.service.namespace`, because the plugin refuses any other condition. Changing other
  conditions or the text asks nothing.
- It is lazy: nothing is asked until a consumer passes `active = true`. The query bar passes it on first use,
  and the fields panel when "all fields" is shown. With `false`, a consumer reads what is there.
- `search` is local and precomputed. It ranks, in order: the short name equal to the term, the short name
  starting with it, the path starting with it, the short name containing it, the path containing it. Within
  each rank it keeps the plugin's order (most services first). When `truncated` is true, the search may
  miss names.
- `useFieldNameSearch(term, active)` asks the plugin for the names containing `term` (one `fields` request
  with `term`, limit `SEARCH_LIMIT` = 1,000, the same window and service conditions), only while `active`
  and the term is not empty. It gives `{ fields, state, truncated }`. The fields panel and the query bar's
  name completion ask it, debounced, when the shared answer is `truncated`, and rank the union of both
  answers with `searchNames(fields, term, limit)` (the same ranks as `search`).

### The newest record (`src/state/newest.ts`)

`useNewestRecord(active)` gives `unknown`, `failed`, `never` or `found` with the record's time `t`. While
`active` it asks one `rows` question of limit 1, newest first, over all time (`after` 1, `before` just after
the moment the question was resolved), with no conditions; on `qd` it costs one call of about 40 ms. An
empty answer with issues is `failed`, not `never`. The empty state asks it when the range holds no logs: it
offers "Go to the newest logs (…)", the hour ending at the first whole minute after that record, and keeps
"Widen the range" only when the wider range could reach records (`emptyOffers`, `src/features/page/empty.ts`).

### Named actions across owners (`src/state/actions.ts`)

A feature writes another feature's parameters only through these. An action that writes several owners is
one history step: `addressStore().setMany({ query: {...}, time: {...} })` pushes once when any changed
parameter pushes, and replaces otherwise.

- `openRecord(id)` and `closeRecord()`.
- `showTraceLogs(traceId, t)`: the conditions become `trace_id in [id]`, the text is cleared, and the range
  is an hour on each side of `t` (nanoseconds). One step.
- `openListAt(anchor)`: the list's anchor (a row id, `t:<ns>`, or `null`). It replaces the step.
- A place in time does not depend on the conditions (`AddressStore.setMany`): while `anchor` is set, a write
  that changes the conditions or the text (`w`, `q`, `qs`, `qm`) and does not set `anchor` itself keeps the
  anchor's time: `t:<ns>` stays, a row id becomes `t:<that row's time>` (from the loaded rows; an unknown row
  is dropped). A change of range keeps the anchor when the new window holds its time, else drops it. The
  list then opens at the anchor; a window that only moved (Refresh, live) returns to the start. A list
  opened at a time shows a thin line "HH:MM:SS is here" at that place (not a row).
- `zoomAsHistoryStep(after, before)`: the chart's drag, an absolute range. It adds a history step, so Back
  returns to the range before.
- `goToTimeAsHistoryStep(range, anchor)`: "go to time". A new range and the list's anchor in one write, one
  history step; under the same range, the range is resolved again and the anchor replaces the step.
- `openAroundView(source, id, closeRecord = false)`: the view around a record, `lv` (`AROUND_VIEW`, `around`)
  and `around` (`aroundParam(source, id)`) in one history step, opened by `around`. `closeRecord` closes the
  record panel in the same step (narrow windows). `closeAroundView()` closes both: Back when the step on top
  opened the view, else a replace.
- `closeListViewAddingCondition(condition, how = 'combine')`: closes the view over the list and adds a
  condition in one history step (similar lines' "show these lines"). `combine` follows `combineConditions`
  and writes nothing when the result is `nothing` or `clash`; `replace` replaces the page's condition of the
  slot. It returns the combination, so the caller can say why nothing changed.
- `recordLink(id, t)`: the shared address with `rec` and `anchor=t:<ns>`, so the list still opens at the
  record's time when the record is gone. `addressStore().linkWith(patch)` is the general form.
- `showServiceLogs(service)`: the logs view and `service.name in [service]` in one history step; `null` is
  "no service name". `SERVICE_KEY` is the key.
- `openAddressAsHistoryStep(address)`: opens a whole address (a saved search) as one step. The lab's
  switches stay.
- `setRangeAsHistoryStep(range)`, and `widenRangeAsHistoryStep(seconds)`: a relative range stays relative,
  and an absolute one keeps its end.
- `showView(main)` and `openListView(view | null)`: they replace the step.
- `openConditionBuilder(key)`: a signal, not a parameter. The fields panel's "add a condition" asks the
  query bar to open its condition builder for `key` (a field path such as `attributes.http.method`).
- The query bar listens with `onOpenConditionBuilder((key) => …)` in an effect, and returns the
  unsubscription the call gives. Only the newest request waits while nobody listens; it is delivered at once
  when the bar subscribes. The bar then opens its builder with `key` chosen and the operator and value empty.
- `addressStore().now()`: the page's clock in milliseconds. It is `fakenow` when set, else the real time.
  Use it instead of `Date.now()`.

### Every call's outcome, page-wide (`src/api/calls.ts`, `src/state/connection.ts`)

- Every call through `src/api/client.ts` reports its outcome to one store, `callOutcomes()`. This covers
  questions in parts and single calls alike, so no feature wraps `fetch`.
- `useConnection()` gives `{ reach, understanding }`:
  - `reach`: the agent cannot be reached, refuses the token (missing or refused), times out (504), or
    answers 502/503. Any answer clears it.
  - `understanding`, per operation: an answer that is not JSON, or drift. Only a good answer of the same
    operation clears it.
  - Each trouble has the failure (its `kind` and details), `since`, `last` and `calls`.
- Drift: in development every answer is checked against `wire.ts`. A mismatch is reported here as an
  understanding trouble, and the answer is still used. Production builds do not check.
  - The check holds the plugin to what it sends (R3 to R6, and `otel-ledger`'s `ops/wire.rs`): every member
    of `status` but `next`, a `detail` on every issue that has one, and no "no value" among counted values.
    `wire.ts` keeps some of these optional, so that the page reads stand-ins.
  - A failed call whose body is the bridge's `{"error": "<text>", "status": <code>}` (a handler error, HTTP
    500) shows the text alone, and is `http` with `handler: true`. The agent's own error body
    `{"status": <code>, "errorMessage": "<text>"}` (a missing or refused token, a body the bridge cannot read)
    also shows its text alone.
  - 401, 403 and the agent's 412 are `unauthorized`.
  - The agent passes the plugin's 400 body through unchanged (L3a, fixture `refusals`).
- `answerSource()` and `subscribeAnswerSource()` (`src/api/client.ts`) say who answered the last call:
  `fake`, `agent` or `null` (no answer yet), from the development server's marks.
- `retryAll()` re-asks every failed question in parts and every failed single call, at once.

### What the answers say about the query (`src/state/outcome.ts`)

- The list publishes from its `rows` view with one line: `usePublishOutcome('list', query, view)`. The stats
  coordinator publishes by itself under `stats`.
- The query bar reads `useMarks(where, text)`, which returns:
  - `searched`: the keys from `status.searched`, and `text` for the free text;
  - `refusals`: the refusal (`{ code, message, at }`) per condition, keyed by the condition's encoding: `Chip`'s `error`;
  - `textRefused`, and `other` for a refusal that names no condition or text.
- An `Outcome` is `{ query, searched, refusal: { code, message, at } | null, failure? }`. It applies only
  while the bar shows the same conditions and text.
- The failures of the current parts, page-wide: `useFailures()` gives `{ source, message, transient }` for
  every publishing source whose answers fail now (`list`, `stats`). `transient` failures retry by themselves
  up to the cap; the others wait for the user.

### The page's live region (`src/state/announce.ts`)

- A line that changes often without anything to announce must not be `role="status"` or `aria-live`. Two
  examples are a heartbeat ("updated 14:03:10") and a count that ticks. Screen readers would read every
  change; use plain text, and `announce()` only for what a person needs to hear.

- `announce(message)` says a short message politely to screen readers. The page frame mounts one
  `LiveRegion`; features do not keep their own. The same message twice is said twice.

### Single calls and retries (`src/api/parts.ts`, `src/api/useParts.ts`)

- A call that is not a question in parts, such as `record`, uses `useSingleCall(op, request)`. Its view is
  `idle`, `loading`, `busy`, `retrying`, `failed` (with `retry()`) or `done` (with `data`); a new request
  aborts the old one. Outside React, use `singleCall(transport, op, request, { signal, onState })`.
- Busy answers wait `busyDelay(retry_after_ms, attempt)` and transient failures wait
  `retryDelay(attempt)`, the same formulas as the runner's.
- The estimate of the time left (`estimateMs`) is the files still to read (`status.remaining.files`) over the
  files read per millisecond of server time, from the first answer to the last. With one answer there is no
  rate yet, so it is `null`. Only answers without `remaining` fall back to the seconds covered.
- The 20-second rule, for every walk of the runner: at the mark, a walk whose estimate of the time left is
  under five seconds (`GRACE_MS`) goes on by itself for five more seconds of server time, once; still not
  done, it waits for "continue" as at the mark. `continue()` and `more()` grant the grace again.
- Transient failures (unreachable, 504, 5xx except the plugin's own error) are retried by themselves at most
  `MAX_ATTEMPTS` (5) times in all, in the runner and in single calls. The plugin's own error (`handler`)
  fails at once: asking again the same way will not pass. After that the state stays `failed` with no `retryAt`, and the
  user's `retry()` starts a new series.

### Rows handed over, and the estimate of a walk

- `PartsRunner.take(forgetRows)`, also `view.take(forgetRows)` on a `useParts` view, hands the current question's rows to the caller and forgets them; the
  resources and scopes stay, because rows refer to them. Called after each part, the runner holds one part
  and the caller holds its own bounded window. The page target still counts the rows handed over
  (`RowsAcc.taken`), so `more(n)` and "the page is full" work as before.
- A `rows` question from an anchor in the middle of the window walks one side of it. Its estimate uses that
  side only (`PartSpec.walk`), so two questions either side of an anchor each say their own time left.
  Coverage (`window`, `coveredFraction`) stays the whole window.
- `rows` anchors take `inclusive` (`wire.ts`, `Anchor`), false when absent; the rule is in the R4 section
  above. A `time` anchor: backward `< t`, forward `>= t`; with `inclusive`, backward `<= t`, forward `> t`.
  An `id` anchor's row is on the page only with `inclusive`. Two pages either side of one instant use the
  same `inclusive` on both sides.

### The registry of keys (`src/state/keys.ts`)

- A feature registers the keys it handles while it is mounted: `useShortcuts(LIST)`, with `LIST` a module
  constant of `{ keys, label, scope }`. Outside React, `registerShortcut(s)` returns the removal.
- The page's sheet reads `useRegisteredShortcuts()`. `clashes(list)` finds two entries that act on one key
  press.
- A shortcut registered by several mounted pieces is listed once, until the last of them removes it. So
  `Menu`, `Dialog` and `Popover` in `src/components/ui/` register their own keys (`menu`: the arrows, Enter
  and Escape; `dialog`: Escape, for dialogs and popovers alike), however many are on the page.
- A view over the list is a scope of its own: `around` and `similar`. While one is shown (the frame calls
  `useListViewShown(shown)`), the hidden list's keys (`list`) are not active: `useRegisteredShortcuts()`
  leaves them out. The view registers its own keys under its scope while it is mounted.

### Shared row helpers (`src/lib/row.ts`, `src/lib/otlp.ts`)

- `serviceOf`, `messageOf` (the text message or `null`), `pairsOf`, `pairKeys` and `messageText` (the message
  or `name=value` pairs).
- `valuesAt` gives the values at a path, as sent. An empty scope name or version counts as none.
  `valuesOrNone` gives `[null]` for none, for menus.
- `rowText` gives the text of a copied row.
- `otlpOf(row, resource, scope)` gives the record as OTLP JSON.

### Smaller pieces

- The value menu of a level (`level` = `warn` …) offers "This level and above". It writes `level gte <level>`
  and drops a set condition that only includes levels (`atLeastLevel` in `src/state/query.ts`).
- Issues name what they cover: `scopedIssueWords(issue, scope)` and `scopedIssueLines(issues, scope, key)`
  (`src/lib/coverage.ts`). The scope `counted` gives "In the counted range: …", `listed` gives "Among the
  files the list has read: …", `names` gives "Among the files read for the field names: …", and
  `downloaded` gives "Among the files the download has read: …".
- `plural(n, noun)` is the one helper for "1 row", "2 rows".

- `ValueMenu` with `actions="copy"` offers only "Copy", for values that are not query keys (times,
  flags). `fieldKey` is then only the label.
- `ValueMenu`'s label shows the first 200 characters of a value (`LABEL_MAX`, `labelOf`) and wraps; its
  actions use the value whole. So a long value can go through the menu.
- `ValueMenu` opens from outside with `open` and `onOpenChange`, and at a point with `at={{ x, y }}` (a
  right-click or a keyboard command on a row): `children` are then not needed. One menu for a whole list.
- `ValueMenu` is not modal and gives the focus back the moment Escape closes it, so a key pressed right after
  Escape reaches the page: to its trigger by default, to `returnFocusTo()` when given (a menu opened at a
  point has no trigger: the list passes its scroller).
- Pinning from `ValueMenu` follows the fields panel's rule (`src/state/pins.ts`): pinning while the defaults
  stand keeps only the defaults the range has. `pinsOf`, `togglePin`, `rowPaths` and `usePinToggle` are
  there for the panel to share.
- `useFieldNames` works without a `FieldNamesProvider` (a shared piece mounted alone in a test): it asks
  nothing and gives no names.
- The address store has per-parameter reading: `useAddressParam(name)` and `useAddressParams(...names)`
  re-render only when those parameters change (a write of `anchor` does not re-render a reader of `rec`).
  `useOwnParams(owner)` works the same way for its owner's parameters. `useAddress()` still reads everything.
- The frozen time of live mode is `src/state/live.ts`: `liveFreeze.set(ms | null)` (live mode, and the
  fields panel's refresh) and `useFrozenAt()`. `fieldsFreeze` and `useFieldsFrozen` are the same, under the
  names the panel uses now.
- The words of coverage are `src/lib/coverage.ts`, one version for the chart, the fields panel and the
  list's search line: `newestWords`, `coverageWords(window, covered, verb)` ("counted the newest 12 of 90
  days"), `leftWords` ("about 40 s left"), `totalWords` ("1,286 in the newest 12 of 90 days"),
  `progressWords` (the line under a part, in every state), `stateWord`, `issueWords`. "Counting" is about
  coverage and "incomplete" about issues; the two are never mixed.
- Lint: `react-hooks/incompatible-library` stays on. A call of `useVirtualizer` disables it on its own line
  with `// eslint-disable-next-line react-hooks/incompatible-library`: the lab does not run the React
  Compiler, which the rule is about. Turning the rule off in `eslint.config.js` would make those lines unused
  directives, which fail the lint.
- `useCountedValues(key)` (`src/state/stats.ts`) gives the counted values of a key when some consumer has
  the field open, else `null`. It registers nothing, so it never causes a request.

### The loaded rows (`src/state/rows.ts`)

The list publishes the rows it holds; other features read them. The list decides how rows load; the store
only shares what is loaded.

- The list calls `rowsStore().publish(key, rows)` (or `publishAcc(key, acc)` with a `rowsSpec`
  accumulation) after each change, and `rowsStore().clear()` when it unmounts. `key` is the question's key.
- Each row is `{ row, resource, scope }`, in page order, with resource and scope resolved.
- Readers use `useLoadedRows()` (re-renders on every publish), `useLoadedCount()` (only when N changes), or
  `useLoadedRowsSelector(select, equals)` for a derived summary (`select` must be stable).
- The pointer: the list calls `rowsStore().setHovered(id | null, t?)`. `useHovered()` gives `{ id, t }` (what
  the chart marks); the list passes `t` for rows the store does not hold. `useHoveredRow()` gives the loaded
  row under the pointer. Both re-render only their own readers, not the readers of the rows.
- The record panel calls `rowsStore().setCurrent(id)` for the row it shows. `useCurrentRow()` gives
  `{ id, previous, next }` among the loaded rows; moving calls `openRecord(id)`, because the address owns
  `rec`.

### Counts that are not a partition

- A record with several values of a key is counted under each value. The series of the chart (`timeline.by`)
  and the values of a field may therefore add up to more than the matches. When that can happen, the chart
  and the fields panel must not show the series as shares of a whole (no stacked percentages, no "rest"
  computed by subtraction).
- When some files could not count a key, the merged values carry `uncounted` (records). Show the counts at
  hand, marked incomplete, with "N of M records could not be counted by value"; `uncountableParts` counts
  calls and depends on the split, so it is not for words.
