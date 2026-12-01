# Record

The record panel (design 3.6): the record's facts, body, groups and search; the OTLP JSON; cut values;
"around this record"; "logs of this trace"; the link to a record. `BASE` and the frozen clock are as in
`README.md`. `R3` stands for `range=1795761296-1796020497&fakenow=1796020496789`.

Read the console at every step: an error there is a failure of the step.

## 1. The panel and its facts

1. Open `BASE/?v=1&R3` and click a row of the list.
   - The record panel opens beside the list, and `rec=<id>` is in the address.
   - At the top: "↑ Previous", "↓ Next", "Close"; then "Copy link to this record" (and "Logs of this
     trace" when the record has a trace id); then the tabs "Fields", "OTLP JSON", "Around this record".
   - The facts: the time with nine digits after the second, its zone, and its source in words ("record
     time", or why another time is used); "observed"; the level as a mark with its letter and name, and
     "sent as" with the severity text and number as sent (or "no severity was sent"); event, trace id,
     span id and flags ("0x01 sampled") when the record has them.
2. Find a row whose time is not the record's own (the list marks it) and open it.
   - The time's source reads "observed time: the record has no time of its own" (or "time of ingestion").
3. Open a record of a service with a map body (a record whose line shows `key=value` pairs).
   - "Body" is a tree: inner nodes fold and unfold with their ▾/▸ button; a field with several values
     (`tags`) shows each value on its own line. Hovering a name shows its full path (`body.user.name`).
4. Look at "Attributes", "Scope" and "Resource".
   - Each has a count, folds with its header, and shows short names with a level mark; hovering a name
     shows the full path (`resource.attributes.service.name`).
   - Fold "Resource", then press Arrow Down: the next record also shows "Resource" folded.
5. Click a value (for example the host name).
   - The shared value menu opens: Include, Exclude, Only this, Copy value, and the field actions. "Include"
     adds a chip to the query bar; the record stays open.
6. Click the level mark and the "sent as" text and number.
   - Each opens the value menu, for `level`, `severity_text` and `severity_number`.

## 2. Moving through the loaded rows

1. With a record open, click inside the panel (not in the search box) and press Arrow Down three times,
   then Arrow Up once.
   - The panel shows the next records of the list in order, and `rec` changes each time. The list's
     highlighted row follows, if the list marks it.
2. Click "↓ Next" and "↑ Previous".
   - They move the same way. At the first loaded row "↑ Previous" is disabled.
3. Type in the search box and press Arrow Down there.
   - The cursor stays in the box; the record does not change.

## 3. Searching within the record

1. Open a record and type a value you see in "Resource" (for example the host name `n0…`) in the search
   box.
   - Only matching fields remain. "Resource" reads "(1 of N)". Groups without a match are hidden.
2. Type part of a field name (for example `pod`).
   - The fields whose name contains it remain, in every group, and in the body tree with their parents.
3. Type `zzz`.
   - "No field of this record matches “zzz”." Clearing the box brings everything back.

## 4. Wide records and long values

1. Open `BASE/?v=1&fake=wide&R3` and open any record.
   - "Attributes" shows a count of several hundred and draws the first 100, with "Show all N" below.
   - The panel scrolls smoothly; typing in the search box stays responsive.
2. Click "Show all N".
   - Every attribute is drawn. Scrolling and searching are still responsive.
3. Open `BASE/?v=1&q=IllegalStateException&qs=all&R3` and open a record from the list.
   - The stack trace is folded to its first lines, with "show all (N lines, N KiB)".
   - Under it: "Cut by the plugin; N KiB in full. Load whole".
4. Click "Load whole".
   - "Loading it whole…", then the note disappears. "show all" now shows the whole stack trace, to its last
     frame. In the network panel, one `record` request was made, and none before the click.
5. Click "show all", then "fold".
   - The value unfolds and folds again.

## 5. OTLP JSON

1. Open a record without cut values and choose "OTLP JSON".
   - The JSON has `resourceLogs[0].resource.attributes`, `scopeLogs[0].scope` and one `logRecords` entry with
     `timeUnixNano` (when the record has its own time), `observedTimeUnixNano`, `severityNumber`,
     `severityText`, `body`, `attributes`, `traceId`, `spanId`, `flags`. Every value is a `stringValue`; a map
     body is a `kvlistValue`; a field with several values is an `arrayValue`.
   - No `record` request was made.
2. Click "Copy JSON" and paste it into a text editor.
   - It is the same JSON, and it is valid JSON.
3. Do steps 4.3 and then choose "OTLP JSON" on that record (before "Load whole").
   - "Some values were cut; loading them whole…" shows briefly, then the JSON holds the whole stack trace.

## 6. Around this record

1. Open `BASE/?v=1&R3&w=in,level,error` and open a record of a service in Kubernetes (its resource has
   `k8s.pod.name`). Choose "Around this record".
   - The address has `around=k8s.pod.name`. The view is named "same pod: <pod name>".
   - The lines show oldest at the top and newest at the bottom; the record is marked "this record" and is in
     the middle of the view. Lines of every level appear, not only errors: the page's conditions do not
     apply.
   - The source buttons list the sources this record has ("same pod", "same container", "same instance",
     "same host", "whole service").
2. Scroll up to the top, then down to the bottom.
   - More lines load at each end; the lines in view do not jump when older ones are added above.
3. Keep loading older lines until the top reads "No older lines within a day of this record. Look a day
   further" (in `fake=small` this comes quickly). Click "Look a day further".
   - More older lines load. The newer side is unchanged.
4. Click "whole service".
   - `around=service` in the address; the name reads "same service: <name>"; lines of other pods of the
     service appear.
5. Click "Copy link to this record", open the link in the same tab.
   - The panel opens on the around view of the same record and source. The network panel shows one
     `record` request, then the `rows` requests of both sides.
6. Click a line.
   - That record opens in the "Fields" tab, and `around` leaves the address.
7. Open the record of the service without a name (its resource has no `service.name`) and choose "Around
   this record".
   - The name reads "same …" for its first source, and "whole service" reads "same service: no service
     name" in its tooltip. Lines appear.

## 7. Logs of this trace

1. Open a record with a trace id, with a free text and a condition on the page. Click "Logs of this trace".
   - The query bar holds one condition: `trace_id is one of <id>`; the free text is empty.
   - The range is absolute, from an hour before the record to an hour after it.
   - The list shows the records of that trace; the record stays open.
2. Press the browser's Back button.
   - The query and range come back. (Today this takes two Back steps: see the report.)

## 8. The link to a record, and records that are gone

1. With a record open and a relative range (`range=24h`), click "Copy link to this record" and open the link
   in a new tab.
   - The range is absolute and holds the record; `rec` and `anchor` are the record's id; the same record is
     shown.
2. Open `BASE/?v=1&R3&rec=1788244496000000000.0.0`.
   - "This record no longer exists. Its file may have passed the retention."

## 9. Busy and failing

1. Open `BASE/?v=1&fake=busy&R3&rec=<an id from step 1.1>` (the record is not in the loaded rows until the
   list loads it; if it shows at once, close it, reload, and open the link before the list answers).
   - "waiting: the plugin is busy (attempt 1)", then the record.
2. Open `BASE/?v=1&fake=failing&fail=http500&R3&rec=<the same id>`.
   - "Could not load the record: … HTTP 500 …" with "Retry". No earlier record's fields show.
3. In the around view with `fake=slow`, each side reads "loading older lines…" for a second, then the lines.

## 10. Narrow windows and themes

1. Open `BASE/checks/narrow.html?width=700&url=` with the address of step 6.1 (URL-encoded).
   - The record opens over the list and fills it; the tabs and buttons wrap and stay usable; the around view
     scrolls inside the panel.
2. Switch to dark colours.
   - The marked record in the around view, the cut notes and the JSON stay readable.
