# Fixtures

Answers of the real `otel-logs` plugin, recorded from the two test agents of turn L3 (2026-12-02; recorded
again in turn L3d-c from the agents rebuilt on `611fdf2e7f`, with R10's `stats` wire: `series` once, buckets
by position, cut marks). `src/api/fixtures.test.ts` runs the validator over every answer, checks that no fixture holds
a token, a host, an agent identity or a value that escaped scrubbing, and feeds some of them to the request layer (`PartsRunner`, the stats
coordinator) to check that their parts add up as the fake's do.

Record them again with:

```sh
node scripts/record-fixtures.mjs qd http://127.0.0.1:29994 /tmp/vk-sjr-otel/l3/.agent-token-qd
node scripts/record-fixtures.mjs qp http://127.0.0.1:29993 /tmp/vk-sjr-otel/l3/.agent-token-qp
node scripts/record-fixtures.mjs live http://127.0.0.1:29993 /tmp/vk-sjr-otel/l3/.agent-token-qp
```

The `live` group (`live-*.json`, agent `live`) is `qp` while streams write into it (turn L3d-a): the last two
minutes, whose records are still in write-ahead files; it records again only while records arrive.

## The form of a fixture

```json
{ "name": "…", "agent": "qd", "op": "rows", "shows": "…", "trimmed": ["rows: first 5 of 50"],
  "exchanges": [{ "request": {…}, "http": 200, "ms": 106, "answer": {…} }] }
```

- `exchanges` are the calls in order: a walk of several parts is one fixture, each continuation the same
  request with the previous answer's `next`.
- `ms` is the time of the call as the recorder saw it.
- The recorder replaces the agents' identities: the machine and instance ids inside record ids (and inside
  `next`) become `000…1`, `000…2`, …. No token is ever written.
- The data comes from public feeds (Bluesky, certificate transparency and BGP feeds, the GitHub archive), but
  its values are the content of third parties: the recorder scrubs them (next section).

## Scrubbed values

No personal data goes into a committed file, public or not. The recorder scrubs every value at recording time,
by one rule.

Kept as they are:

- keys and field paths everywhere, and the structure;
- numbers that are counts, times, sizes and statuses (`t`, `observed`, bucket starts, counts, `took_ms`,
  `remaining`, …);
- record ids and `next` (with the stand-in machine and instance ids);
- the members `level`, `severity_text`, `severity_number`, `flags`, `t_source` and `event_name` of a row;
- issue kinds, error codes, and the plugin's own messages and details. A refusal's message quotes only values of
  1 or 2 characters, which scrubbing keeps; the recorder fails if a message quotes a value it scrubbed;
- values of `service.name` and `service.namespace` (as resource attributes, in conditions, in `stats` and
  `suggest` by those keys), and scope names: they name our own collectors and feeds;
- values of 1 or 2 characters, and `true`, `false` and `null`.

Scrubbed, wherever they appear: the values of row `fields`, resource attributes, scope versions and attributes,
`record` bodies and attributes, `stats` series and `values` entries, `suggest` values, and the same values in
the requests (condition values, free-text terms, `suggest` terms).

The stand-in of a value is a function of the value alone: an HMAC-SHA256 of the value, with a constant key in
the script, gives one byte per character. So the same value has the same stand-in in every fixture, in requests
and answers alike, and equal values stay equal. The stand-in keeps the shape of the value:

- the same length, character by character;
- a letter (of any script) becomes a letter of the same case from the reduced alphabet `jkqvwxz` (`JKQVWXZ`).
  These letters hold no vowel, so a real word, login or host name almost never survives, and a test can tell a
  stand-in from real content: a token whose letters are all from this alphabet is a stand-in;
- a digit becomes a digit; a leading `0` stays `0` and any other leading digit stays non-zero, so a number in
  text stays a number of the same length;
- whitespace, newlines and ASCII punctuation stay in place (`/ : . - _ @ [ ] { } " ,` and the others); any other
  character (an emoji, a symbol) becomes `*` (two for a character of two UTF-16 units, so the length stays);
- the URL schemes `http`, `https`, `ws`, `wss` and `at` before `://`, and the DID methods `did:plc:` and
  `did:web:`, stay, so a URL still looks like a URL and a DID like a DID;
- the first octet of a dotted IPv4 address becomes `0`, `10` or `240` (by its length: 1, 2 or 3 digits), so a
  stand-in address is never a public one;
- a value that parses as a JSON text is scrubbed inside: its keys stay, its strings are scrubbed as values, the
  digits of its numbers change, and the result is still valid JSON.

Requests and the rows they return must still agree after scrubbing. `in` and free-text `equals` agree by
themselves (equal values stay equal). For `contains`, the recorder picks terms that scrubbing keeps: a kept
service name, or punctuation (`:`, `://`, `.`). The recorder checks every `rows` and `suggest` exchange again
after scrubbing and marks a fixture whose relation was lost in its `shows` (none is, as recorded).

`src/api/fixtures.test.ts` guards the rule: no scrubbed value of any fixture holds `github`,
`githubusercontent`, `bsky`, a `did:plc:` id, a URL host, an e-mail domain whose letters are not all from the
reduced alphabet, or a dotted IPv4 address whose first octet is not `0`, `10` or `240`.

## Trimmed answers

Large answers are cut where the shape repeats; `trimmed` says what was cut.

- `rows-first-page` and `rows-continuation`: 5 rows of each page of 50 (the request still says `limit: 50`).
- `qp-rows-newest`, `qp-rows-searched-wal`: 5 rows of each page.
- `stats-values-low-mid-high`: the first 20 values of each key; `values` plus `null` plus `uncounted` therefore
  make `matches` only for the keys that were not cut.
- `fields-first-part`, `fields-complete`, `qp-fields-all`: the first 40 field names.
- `stats-values-cut`: the first 50 values; its `cut` keeps the positions among them.

## The fixtures

Agent `qd` holds one day (2026-10-27 UTC) of three services; most requests ask 11:00 to 12:00 of that day.
Agent `qp` holds about two days to 2026-12-01 10:18 UTC of 18 services, and since L3d-a the records its three
streams write; its `qp-*` fixtures ask the set's own hours, whose files are sealed, and the `live-*` ones the
last minutes, read from write-ahead files.

| Name | Operation | What it shows |
|---|---|---|
| `rows-first-page` | rows | The first backward page of an hour: newest first, `next`. |
| `rows-continuation` | rows | The same request with `next`: the following rows. |
| `rows-forward` | rows | A forward page from the start of the hour. |
| `rows-time-anchor` | rows | Backward and forward pages either side of 11:30:00. |
| `rows-id-anchor` | rows | Pages either side of a record id, the backward one inclusive. |
| `rows-anchor-gone` | rows | An id anchor whose file does not exist: `anchor_gone`, the page continues. |
| `rows-condition` | rows | An `in` condition on `attributes.bgp.type`. |
| `rows-searched` | rows | `contains` (the term `:`) on a high-class field: `status.searched` names it. |
| `rows-text-contains` | rows | Free text `contains` over the body (the term `://`). |
| `rows-text-equals` | rows | Free text `equals` over every field. |
| `rows-max-bytes` | rows | A page cut by `max_bytes` (2 rows of 50). |
| `rows-empty` | rows | No match: an empty page, complete. |
| `rows-empty-window` | rows | 23:00 to 24:00, which holds no records. |
| `stats-timeline-total` | stats | One-minute buckets of an hour, every part. |
| `stats-timeline-level` | stats | The timeline by `level` (only `info` in this data). |
| `stats-timeline-service` | stats | The timeline by service name. |
| `stats-timeline-mid` | stats | The timeline by a mid-class field (`bluesky.commit.collection`), 30 to 40 values a bucket. |
| `stats-values-low-mid-high` | stats | Values of `bgp.type`, `bgp.peer_asn` and `bluesky.did`: the last uncounted. |
| `stats-day-first-part` | stats | The first part of a whole day: `next`, `remaining`. |
| `stats-condition-complete` | stats | A timeline and values under a condition, complete. |
| `stats-series-walk` | stats | The day by service in half-hour buckets, its parts (two, as recorded): each answer names its own `series`; the page merges them by name. |
| `stats-values-cut` | stats | Values of `body.commit.record.description`, first part: `cut` marks the entries cut at 256 bytes (R10). |
| `fields-first-part` | fields | Names of a whole day, limit 20,000: truncated, a `budget` issue, `next`. |
| `fields-complete` | fields | Names of one service over an hour, complete. |
| `fields-term` | fields | Names containing `bgp`. |
| `suggest-key` | suggest | The five values of `attributes.bgp.type`. |
| `suggest-term` | suggest | Values of a mid-class field containing `.`. |
| `suggest-body` | suggest | `body` with a term: no values (every body of this data is a map). |
| `suggest-level` | suggest | `level`: the fixed list. |
| `suggest-no-match` | suggest | No value matches. |
| `suggest-refused-key` | suggest | `trace_id`: 400 `key_not_allowed`. |
| `record-found` | record | A record found: the row whole, its resource and scope. |
| `record-gone` | record | An id whose file does not exist: `gone`. |
| `record-malformed-id` | record | 400 `invalid_id`. |
| `refusals` | rows (and others) | Every 400 the query bar and a broken request can cause: `invalid_regex`, `repeated_condition`, `invalid_number`, `unknown_level`, `operator_not_allowed`, `invalid_id`, `no_values`, `unknown_key`, `unknown_operator`, `empty_term`, `out_of_range` (also R10's two: a timeline by a field over more than 2,000 buckets, and more than 64 conditions), `invalid_request`, `invalid_window`, `condition_not_allowed`, `invalid_next`, `unknown_op`, and the agent's own `{status, errorMessage}` for a body that is not an object. |
| `qp-rows-newest` | rows | The newest hour of the mixed set, three pages. |
| `qp-rows-searched-wal` | rows | `contains` on the service name over that hour (answered from bitmaps: `searched` stays empty). |
| `qp-stats-all` | stats | The whole set by service in hourly buckets, complete. |
| `qp-fields-all` | fields | Names of the whole set: first part. |
| `qp-suggest-service` | suggest | The 18 service names. |
| `live-rows-head` | rows | The newest rows while records arrive, two pages within the newest second: their `covered` is empty (`after` equals `before`). |
| `live-rows-head-searched` | rows | `contains` on the service name over the last two minutes while records arrive: `searched` stays empty. |
| `live-stats-head` | stats | Live mode's head count: the last two minutes by service in 10-second buckets, two parts. |
| `live-record-wal` | record | A record of a write-ahead file read moments after it arrived. |
