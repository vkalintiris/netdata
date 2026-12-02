# Record

The record panel (design 3.6): the record's facts, body, groups and search; the OTLP JSON; cut values and a
body of megabytes; "around this record", a view over the list; "logs of this trace"; the link to a record.
`BASE` and the frozen clock are as in `README.md`. `R3` stands for
`range=1795761296-1796020497&fakenow=1796020496789`.

Read the console at every step: an error there is a failure of the step. The window never scrolls as a
whole (`document.scrollingElement.scrollTop` stays 0).

## 1. The panel and its facts

1. Open `BASE/?v=1&R3` and click a row of the list.
   - The record panel opens beside the list, and `rec=<id>` is in the address.
   - At the top: "↑ Previous", "↓ Next", "Close"; then "Copy link to this record", "Logs of this trace"
     (when the record has a trace id) and "Around this record"; then the tabs "Fields" and "OTLP JSON".
   - The facts: the time with nine digits after the second, its zone, and its source in words ("record
     time", or why another time is used); "observed"; the level as a mark with its letter and name, what it
     is taken from ("from the severity number 18", "from the severity text …", or "no severity was sent"),
     and "sent as" with the severity text and number; the service; event, trace id, span id and flags
     ("0x01 sampled") when the record has them.
2. Find a row whose time is not the record's own (the list marks it) and open it.
   - The time's source reads "observed time: the record has no time of its own".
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
7. Click the time, the observed time and the flags.
   - Each opens a menu with only "Copy": they are not keys of the query.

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
   - Each match is marked; the current one in a stronger colour. Beside the box: "1 of N matches", with ↑
     and ↓.
2. Type part of a field name (for example `pod`).
   - The fields whose name contains it remain, in every group, and in the body tree with their parents.
3. Type `e`, press Enter, then Shift+Enter twice.
   - The count moves to "2 of N", then back to "N of N": the steps wrap. The panel scrolls the current
     match into view; the search box stays at the top.
4. Fold "Resource", then type the host name.
   - "Resource" opens for its match, the current one. With a term that matches elsewhere first, a folded
     group says "· K matches inside" on its header.
5. Type `zzz`.
   - "Nothing in this record matches “zzz”." and "no match". Escape clears the box and brings everything
     back.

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

## 5. A body of megabytes

1. Open `BASE/?v=1&R3&w=in,attributes.lab.case,megabyte-body` and open the first row.
   - The body shows its first lines and "Cut by the plugin; 1.4 MiB in full. Load whole".
2. Click "Load whole".
   - In about 0.2 s the note goes; the body still shows its first lines, with "show all (28,566 lines,
     1.4 MiB)" and "copy the whole value". The page stays responsive.
3. Click "show all".
   - The whole body opens in a box of its own that scrolls; only the lines in view are drawn (about 45 rows
     in the page). Scrolling it is smooth.
4. Type `frame28000.` in the search box.
   - "1 of 1 match" at once; the box scrolls to the line of `Frame28000.`, marked. `frame1` gives "1 of
     10,000+ matches" without a freeze.
5. Click "copy the whole value" and paste into a text editor.
   - "Copied the body (1.4 MiB)." shows; the paste is the whole body, to its last frame.
6. Choose "OTLP JSON".
   - The JSON shows in a box that draws only the lines in view; "Copy JSON" copies all of it.

## 6. OTLP JSON

1. Open a record without cut values and choose "OTLP JSON".
   - The JSON has `resourceLogs[0].resource.attributes`, `scopeLogs[0].scope` and one `logRecords` entry with
     `timeUnixNano` (when the record has its own time), `observedTimeUnixNano`, `severityNumber` (a number),
     `severityText`, `body`, `attributes`, `traceId`, `spanId`, `flags`. Other values are `stringValue`; a
     map body is a `kvlistValue`; a field with several values is an `arrayValue`.
   - No `record` request was made.
2. Click "Copy JSON" and paste it into a text editor.
   - It is the same JSON, and it is valid JSON. "Copied the record as OTLP JSON (N KiB)." shows.
3. Do steps 4.3 and then choose "OTLP JSON" on that record (before "Load whole").
   - "Some values were cut; loading them whole…" shows briefly, then the JSON holds the whole stack trace.

## 7. Around this record

1. Open `BASE/?v=1&R3&w=in,level,error`, open a record of a service in Kubernetes (its resource has
   `k8s.pod.name`) and click "Around this record".
   - The list gives way to a view of the full width: "Lines of pod <pod> around <time with zone>, whatever
     the filters", with "← Back to the list" and the panel beside it. The address has `lv=around` and
     `around=k8s.pod.name:<id>`; one history step was added.
   - Oldest lines at the top, newest at the bottom; the record is marked "the view is around this" and "open"
     and sits in the middle (or at the end when there are no lines past it). Lines of every level appear.
   - "Same source, narrowest first:" lists the sources the record has (pod, container, instance, host,
     service), the shown one pressed; the line count at the right.
2. Scroll up to the top, then down to the bottom.
   - More lines load at each end; the lines in view do not jump when older ones are added above.
3. Keep scrolling up until the top reads "No older lines within a day of the record. Look a day further"
   (in `fake=small` this comes quickly). Click "Look a day further".
   - The lines stay; more older lines load when there are any ("… within 2 days …" otherwise).
4. Choose "service <name>".
   - `around=service:<id>`; the title reads "Lines of service <name> …"; each line shows its own pod in a
     column. Choose the pod again: back to the pod's lines. The record stays in the middle each time.
5. In `fake=default`, with the service source of `frontend`, keep scrolling up.
   - It stops at "5,000 lines held, the most this view keeps. To read further, open a line near this end and
     choose “Lines around it”."
6. Click a line.
   - That record opens in the panel (no `record` request); the line is marked "open"; the view stays around
     the first record. A line reads "The record panel shows another line." with "Lines around it" and "Back
     to the record of <time>".
7. Click "↓ Next" and "↑ Previous" in the panel.
   - They walk the view's lines (down is newer), and the view keeps the open line in sight.
8. Click "Lines around it".
   - The title's time changes; the clicked record is the new centre, in the middle.
9. Click a line, then "Back to the record of <time>".
   - The centre opens in the panel again and comes to the middle.
10. Reload.
    - The same view, source, centre and open record come back.
11. Press Back.
    - The list returns as it was (its rows, the open record of step 1). Forward reopens the view.
12. Click "Close" in the panel while the view is open.
    - The panel closes; the view stays. "← Back to the list" then goes back to the list.
13. Focus the lines (Tab) and use Arrow Up and Down, Page Up and Down, Home, End, then Enter.
    - A cursor line moves; Enter opens it in the panel.
    - Press `?`: the sheet lists these keys and Escape under "In the lines around a record", and no keys "In
      the list". Close the sheet; Escape on the lines goes back to the list, and `?` then lists the list's
      keys again.
14. Open the record of the service without a name (its resource has no `service.name`) and click "Around
    this record".
    - The title reads "Lines of <its first source> …"; the last source reads "no service name". Lines
      appear.

## 8. Logs of this trace

1. Open a record with a trace id, with a free text and a condition on the page. Click "Logs of this trace".
   - The query bar holds one condition: `trace_id is one of <id>`; the free text is empty.
   - The range is absolute, from an hour before the record to an hour after it.
   - The list shows the records of that trace; the record stays open.
2. Press the browser's Back button once.
   - The query and range come back.

## 9. The link to a record, records that are gone, and records that cannot be read

1. With a record open, click "Copy link to this record" and open the link in a new tab.
   - "Link to this record copied." shows. The link has an absolute range holding the record, `rec` the
     record's id and `anchor=t:<its time>`; the new tab shows the same record, and the list opens at it.
2. Open `BASE/?v=1&R3&rec=1788244496000000000.0.0`.
   - "This record no longer exists: its file may have passed the retention."
3. Open `BASE/?v=1&fake=small&R3&lv=around&around=service:1796019103611609004.32.0` (a service `small`
   does not have).
   - The view says "The record this view was around no longer exists …" with "← Back to the list".
4. Find an `unreadable` record (`w=in,attributes.lab.case,unreadable`), note its id, and open
   `BASE/?v=1&R3&w=in,level,fatal&rec=<id>` (the list does not hold it).
   - "The file that holds this record could not be read (…). It still exists: try again in a moment." with
     "Retry". It is not called gone.

## 10. Busy and failing

1. Open `BASE/?v=1&fake=busy&R3&rec=<an id from step 1.1>` (the record is not in the loaded rows until the
   list loads it; if it shows at once, close it, reload, and open the link before the list answers).
   - "The agent is busy; asking again (attempt 1)…", then the record.
2. Open `BASE/?v=1&fake=failing&fail=http500&R3&rec=<the same id>&lv=around&around=service:<the same id>`.
   - The panel reads "Could not load the record (… answered with an error …); trying again (attempt N)…", then "Could not
     load the record: … answered with an error …" with "Retry"; the view says the same of the record it is around. No
     earlier record's fields show.
3. In the view with `fake=slow`, each side reads "loading older lines…" for a second, then the lines.

## 11. Narrow windows and themes

1. Open `BASE/checks/narrow.html?width=700&url=` with the address of step 1.1 and a record open
   (URL-encoded), and click "Around this record".
   - The panel steps aside and the view fills the list's place; its title is cut with an ellipsis and the
     source buttons wrap.
2. Click a line.
   - The record opens over the view. "Close" returns to the view; "↑ Previous" and "↓ Next" walk its lines.
3. Switch to light and to dark colours.
   - The marked record and the open line in the view, the matches of a search, the cut notes and the JSON
     stay readable.
4. Drag the panel's handle, or focus it and use the arrow keys.
   - The panel widens and narrows; the view and the panel share the width.

## 12. Second visit

1. A link that opens the view around a record and the panel on the same record (`rec=<id>&lv=around&
   around=service:<id>`, a record the list does not hold). Before it, `GET /__fake/counts?reset=1`.
   - `/__fake/counts` shows the same `record` count as the panel alone (`rec=<id>` only): the panel shows
     the view's answer. In development strict mode each count is 2 (one call aborted).
2. The `json-body` record (`w=in,attributes.lab.case,json-body`, 3 days): open it.
   - The body is a tree of about 200 rows, with "Show 100 more of 300" under the array; a long string folds
     with "show all (…)" and "copy the whole value".
   - Search the record for `lat`: the tree narrows to `order › customer › address › geo › lat`, though
     `geo` was folded.
   - "Text": the body as one line of JSON, folded to its start, through the value menu, with "show all (1
     line, 18 KiB)" and "copy the whole value". "Tree" returns.
3. A value longer than 1,000 characters (the megabyte body after "Load whole"):
   - It opens the value menu (its label is the value's start); "copy the whole value" stays beside it.
4. In the view around a record, two lines in one millisecond show nanoseconds, as in the list; others show
   milliseconds.

## Usability pass 2

1. Open a record, then add a condition the record does not match (or a range that does not hold it).
   - The panel stays open and says in one line "This record is not among the lines of the current search."
     A record of the current lines says nothing (when it is not loaded, one `rows` call of one row from the
     record decides).
2. "Around this record" with the list newest first, then oldest first.
   - The lines follow the list's order: newest first puts the newer lines above the record.
3. "Copy link to this record": a toast says it was copied; when the browser refuses (or does not answer in
   two seconds), the dialog with the link to copy by hand opens.
