# OpenTelemetry logs lab

The lab is a web page for the logs of the Netdata Agent's OpenTelemetry plugin. It uses the new operations of
the `otel-logs` Function: `rows`, `stats`, `fields`, `suggest` and `record`. The design is in the status
repository of this effort (`query/ui-design/design.md`). Nothing in the Agent's build refers to this directory.

The plugin does not have the new operations yet. A fake plugin in `src/fake/` answers them from generated
data, so you can build and test the page without an agent.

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
| `fake` | `default`, `small`, `wide`, `slow`, `failing`, `busy` | The data and the behaviour. `slow`: each part takes one second. `failing`: continuations fail. `busy`: each request is busy twice. |
| `fail` | `http500`, `unreachable`, `unauthorized`, `forbidden`, `timeout`, `not_json`, `bad_request` | With `fake=failing`: every call fails this way. |
| `seed` | a number | Other data. |
| `fakenow` | milliseconds since the epoch | Freezes the fake's clock. The check lists use it. |
| `probe` | `1` | Shows the foundation's own slot contents, also where a feature fills the slot. |

Data sets: `default` has 36 services over 72 hours; `small` has 3 services over 6 hours; `wide` has 6 services
whose records have hundreds of attributes.

### Against an agent

```sh
echo "<bearer token>" > .agent-token
OTEL_LOGS_LAB_AGENT=http://127.0.0.1:19999 pnpm run dev
```

The development server forwards `/api` to the agent and adds the token as a bearer token. It reads the token
file on each request. `OTEL_LOGS_LAB_TOKEN_FILE` sets another file. `.agent-token` is not tracked. The page
sends no request to any other host.

## Checks

| Script | What it does |
|---|---|
| `pnpm run typecheck` | TypeScript, strict. |
| `pnpm run lint` | ESLint, no warnings allowed. |
| `pnpm run test` | Vitest tests (`src/**/*.test.ts` and `*.test.tsx`; components run in jsdom). |
| `pnpm run build` | The production build into `dist/`. |
| `pnpm run check` | All of the above. Logs go to `test-results/check/`. |

There are no automated browser tests. What needs a browser is in check lists in `checks/`. They are
walked through Claude in Chrome.

## Directories

| Directory | Contents |
|---|---|
| `src/api/` | `wire.ts` (the types of the operations and the nanosecond helpers), `validate.ts` (checks answers against the types), `client.ts` (one function per operation, typed failures), `parts.ts` and `useParts.ts` (answers that arrive in parts). |
| `src/state/` | `address.ts` (the schema of the address), `store.ts` (the address as the page's state, and its hooks), `query.ts` (the query model), `actions.ts` (writes across owners). |
| `src/lib/` | `level.ts` (the derived level), `fieldpath.ts` (short names and levels of fields), `time.ts` (formatting, zones, calendar days). |
| `src/components/` | Shared pieces: `ValueMenu`, `Chip`, `LevelMark`, `FieldMark`, `TimeText`, and Radix wrappers in `ui/`. |
| `src/app/` | The frame of the page, its slots and their placeholders, the theme and the development panel. |
| `src/features/` | One directory per feature. Empty in the foundation. |
| `src/fake/` | The fake plugin and the middleware that serves it. |
| `checks/` | Check lists for the browser, one file per area. |
| `fixtures/` | Answers recorded from the real plugin, later. |

## How a feature joins the page

A feature lives in `src/features/<name>/`. It does not edit files outside that directory, except that it adds
its own check list `checks/<name>.md`. Its `index.ts` or
`index.tsx` exports `slots`, a list of `{ slot, order, Component }`. The frame finds every feature at build
time. A slot with no feature shows the foundation's placeholder.

| Slot | Region | Features that fill it |
|---|---|---|
| `bar` | The bar of time and actions | `time`, `live`, `download`, saved searches, copy link |
| `query` | The query bar | `query` |
| `chart` | The chart | `chart` |
| `fields` | The fields panel (a drawer on narrow windows) | `fields` |
| `list` | The list | `list` |
| `record` | The record panel (over the list on narrow windows); shown when `rec` is set | `record` |

Services at a glance (design 3.11) has no slot yet.

### The address parameters and their owners

A feature writes only its own parameters, with `useOwnParams(owner)`. It reads any parameter with
`useAddress()`. A change of the range, the conditions or the text adds a step to the browser's history. Any
other change replaces the current step.

| Owner | Parameters |
|---|---|
| `time` | `range` (`15m`, `2d`, or `<after>-<before>` in seconds), `zone` (`local` or `utc`) |
| `live` | `paused` |
| `query` | `w` (conditions, repeated), `q` (free text), `qs` (`body` or `all`), `qm` (`contains` or `equals`) |
| `chart` | `by` (the chart's field) |
| `fields` | `pin`, `open` |
| `list` | `view`, `cols`, `order`, `anchor` (a row id, or `t:<nanoseconds>`) |
| `record` | `rec`, `around` |
| `lab` | `fake`, `fail`, `seed`, `fakenow`, `probe` |

When a feature must change another feature's parameter, it calls a function in `src/state/actions.ts`, for
example `openRecord(id)`. The value menu writes `pin`, `open` and `cols` for the fields panel and the list.

### The shared pieces every feature uses

- `useParts(spec, request)` for every `rows`, `stats`, `fields` and `suggest` question. Do not call these
  operations another way.
- `useQuery()` for the query of the current question. Its window is fixed per question.
- `useQueryModel()` to change conditions and text.
- `ValueMenu` around every value shown (list, record, fields, legend).
- `Chip` for a condition, `LevelMark` for a record's level, `FieldMark` for a field's level, `TimeText` and
  `src/lib/time.ts` for times.
- The Radix wrappers in `src/components/ui/` for menus, tooltips, popovers and dialogs.
