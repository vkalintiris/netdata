# List

The list of records (design 3.5): lines and table, both orders, loading at both ends by row identity, at
most 5,000 rows held, the place in the address, the line of a rare search, click, selection and copy, the
value menu, the keyboard. The conventions are in `README.md` (`BASE`, `fakenow`, the own server and tab).

`A` below is `BASE/?v=1&fakenow=1796020496789`. Add `&zone=utc` where a step compares times.

Notes from the walks:

- Use absolute ranges (`range=<after>-<before>`) for scrolling and anchor steps. A relative range is live, and
  live mode polls beside the list. `D` below is `range=1795934097-1796020497` (24 hours up to the frozen
  clock); `H` is `range=1795999000-1796020497` (6 hours).
- While other agents edit shared files, a hot update can blank the page or remount the list (hook order,
  CSS). Read the console: an error from a file outside `src/features/list/` is not this list's. Reload and
  repeat the step.
- The page's tools may redact row ids in what they return; compare rows by their time text
  (`[data-time]`) or a hash of the id.

## 1. Lines

1. Open `A&range=6h`.
   - Each row reads: time with milliseconds, a level mark (colour and letter), the service, the message.
     Above the list: "Lines | Table", "Newest first | Oldest first", "Wrap", "200 rows loaded", and
     "times in UTC…". At the top of the list: "Newest end of the range (…)".
   - Rows of a map-body service whose body has a leaf named `message`, `msg` or `text` show that leaf's text
     as the message (the shallowest such leaf). Rows of the other map-body services show `name=value` pairs:
     the body's leaves first (`summary=`, `user.name=`, …), then attributes (`code.function=`, …), as many as
     fit; a `+N` at the end when some did not fit. Names are grey, values plain.
   - Rows that share a millisecond with a neighbour show nine digits after the second; others show three.
   - Some rows carry a small boxed `o` after the time; hovering it says the record is ordered by the time
     it was observed (it has no time of its own).
2. Click "Wrap".
   - Long messages (error rows with stack traces; search with `&q=exception`) show at most three lines.
     The rows below move down without a jump of the view; rows above the view do not shift what you see.
   - Click "Wrap" again: one line per row. Reload: the choice is kept (browser storage).
3. Open `A&range=6h&q=timeout`.
   - Every "timeout" in messages is marked (yellow with an underline). With `&qs=all`, values of pairs
     and the service are marked too.

## 2. Scrolling far in both directions, and the bound

1. Open `A&D`. Scroll down steadily (mouse wheel or the scrollbar), for a long way.
   - New rows appear before the end is reached; there is never a blank stretch longer than a moment.
   - The count above the list grows by 200 at a time. Past 5,000 it stays at 5,000 and reads "(at most
     5,000 are held)". The scrollbar thumb does not jump while you scroll, and the rows under the pointer
     do not move when rows far above are let go.
   - At the top of the list a line reads "Rows here were let go; they load again as you scroll."
   - The lines at both ends of the list keep one height whatever they say: the rows never move because a
     line above them appeared, grew a button or vanished. (A walk found a 3 px shift from this.)
2. Scroll back up all the way.
   - Rows load again above the view as you near the top, 200 at a time, and the view does not jump when
     they arrive. At the very top "Newest end of the range (…)" returns.
   - A precise form: stop with the scroll 40 rows below the top of a held list whose top was let go, note the
     row under a fixed point; when the page above arrives the same row stays under that point, to the pixel.
3. Drag the scrollbar thumb quickly to the bottom and back to the top.
   - Nothing freezes. The rows load at the end you stop at.
4. Open `A&range=2h` and scroll to the very bottom.
   - The last line reads "Oldest end of the range (…)" and loading stops.

## 3. The place in the address

1. Open `A&D`, scroll down about 1,000 rows and stop.
   - Within half a second the address gains `anchor=<id>` (the id of the row at the top). The browser's
     history does not grow (Back leaves the page or returns to the previous question).
2. Copy the address into a new tab (or reload).
   - The list opens with that same row at the top, rows above it can be scrolled to, and nothing jumps
     when they arrive.
3. Scroll back to the very top.
   - `anchor` leaves the address.
4. Open `A&D&zone=utc&anchor=t:1796010000000000000`.
   - The top row is the newest row at or before 03:40:00 UTC (03:39:59.124), at the very top of the view,
     with "400 rows loaded" (one page each side). Scrolling up shows newer rows.
   - Not a page more: a walk found the view landing 200 rows too high and 1,400 rows loaded, when pages
     above were asked before the scroll to the row had landed.
5. Type a free text in the query bar (or add a condition) after scrolling down.
   - The list returns to the newest end, `anchor` leaves the address. Back restores the earlier question
     and the list opens where you were.
6. Click "Oldest first" while scrolled down.
   - The row that was at the top stays at the top; the rows below it are now newer ones.
7. Open a link to a row whose file is gone: `A&D&zone=utc&anchor=1796010000000000000.999.0` (the fake has
   no service 999, so the plugin answers `anchor_gone`).
   - A note above the list reads "The record of this link no longer exists; the list opens where it was."
     The top row is the newest row at or before 03:40:00 UTC. The issues line below does not say it again.

## 4. A rare search, slow, busy and failing

1. Open `A&range=1795761296-1796020497&q=out%20of%20memory%3A%20killing%20worker%20999&fake=slow`.
   - At the bottom a line reads "Searched back to <time>, N found; about … left" with "Stop", and the
     time moves back about once a second.
   - "Stop" turns it into "Stopped: searched back to …" with "Continue". "Continue" goes on.
   - After 20 seconds of server time it reads "Paused after 20 s of server time: …" with "Continue", and
     it does not go on by itself, also when you scroll. The fake's three days take only about 7 parts, so this
     pause is not reached with the fake data; the unit tests cover it (`session.test.ts`, `words.test.ts`).
   - With nothing found, the list ends with "No records match in this range." and the issues line below.
2. Open `A&range=6h&fake=busy`.
   - The bottom line reads "Waiting: the plugin is busy (attempt 1)", then the rows arrive.
3. Open `A&range=6h&fake=failing`.
   - The first page arrives; scrolling to the end shows "Could not load more rows: The agent answered HTTP
     500 …" with "Retry". The rows already shown stay.
4. Open `A&range=6h&fake=failing&fail=unreachable`.
   - No rows; the line reads "Could not load rows: The agent cannot be reached." with "Retry". No rows of an
     earlier question show.
5. Open `A&range=1795761296-1796020497`.
   - Below the list, one line per issue, each naming what it covers: "Among the files the list has read: N
     files only in remote storage could not be fetched", "Among the files the list has read: N files could
     not be read …" (the fake has both). It is below so that its arrival never moves the rows. The chart's
     lines say "In the counted range: …": two numbers about two different sets of files.

## 5. Wide records

1. Open `A&range=6h&fake=wide` and scroll quickly for a while.
   - Scrolling stays smooth. Rows draw at once; no row shows hundreds of values. Measured: frame time p50
     17 ms, p95 19 ms while scrolling 600 px every 25 ms. Single frames of ~110 ms when a wide page arrives
     come from the development build validating each answer (`api/client.ts`), not from drawing rows.
2. Switch to "Table" and add a few columns from a value's menu ("Show as column"), including one of the
   `app.config.kNNN` attributes from the record panel.
   - Cells fill; a cell with several values shows each in its own box. The table scrolls sideways.

## 6. Table

1. Open `A&range=6h&view=table`.
   - Columns: time, level, service.name, body, and a hint to add columns from a value's menu.
2. Right-click a host name in the record panel or the list and choose "Show as column" (or open
   `A&range=6h&view=table&cols=resource.attributes.host.name&cols=attributes.http.route`).
   - The header shows the field mark and short name with "×". "×" removes the column. Cells without a
     value read "no value" in grey italics.

## 7. Click, selection, copy, value menu

1. Click a row (not a drag).
   - The record opens (`rec` in the address). The row gets a bar on its left edge.
2. Drag across three rows to select text and copy (Ctrl+C); paste into a text field.
   - Three lines, each a whole row: time with nanoseconds and zone, level, service, the whole message
     (not cut at the line's end). No record opened from the drag.
   - Without a clipboard to paste into, a `copy` listener on `window` that reads
     `e.clipboardData.getData('text/plain')` shows what the list put there.
3. Select a part of one message and copy.
   - Only the selected characters are copied.
4. In the table, select across rows and copy.
   - Tab-separated: time, then the shown columns.
5. Right-click a service name in a row.
   - The shared value menu opens at the value: Include, Exclude, Only this, Copy value, Pin, Show as
     column, Open its values. "Include" adds the condition chip. Escape closes the menu and the list keeps
     the keyboard focus.
6. Move the pointer over rows.
   - The chart marks the instant of the row under the pointer (the list publishes it to the store of loaded
     rows); leaving the list removes the mark.

## 8. Keyboard

1. Click into the list (or Tab to it), then press Down a few times.
   - A cursor (a coloured bar and a shaded row) moves down one row at a time; the view follows it. Up
     moves back. Page Down and Page Up move by a screen, Home and End to the first and last loaded row
     (End loads more).
2. Press Enter.
   - The record of the cursor's row opens.
3. Press Right twice, then Shift+F10 (or the menu key).
   - An outline moves across the values of the row (level, service, then the message or pairs); the value
     menu opens at the outlined value.
4. With nothing selected, press Ctrl+C and paste.
   - The cursor's row, whole.

## 9. Narrow and dark

1. Open `BASE/checks/narrow.html?width=700&url=%2F%3Fv%3D1%26fakenow%3D1796020496789%26range%3D6h`.
   - The toolbar stays one row (what does not fit is cut at its end); rows keep their time, level and
     service and the message is cut at the edge.
2. Switch to dark colours.
   - Text, marks, the cursor and highlighted text stay readable.

## 10. Live, density, a failed refresh, the open record

`L` below is `A&fake=live&range=1796019000-1796020497&w=in,resource.attributes.service.name,checkout`:
the `live` scenario, where `checkout` writes every 2 s. Until the live feature calls `listHandle.add`, drive it
from the console: the page exposes nothing global, so the steps take rows from the store of loaded rows
(`rowsStore().get().rows`, reachable through the module `/src/state/rows.ts` with `await import(...)`) and
the handle from `/src/features/list/index.ts`.

1. On `L`, scroll down a little, then add three rows from the console: one with a time 1 ns newer than a row
   below the view, one newer than the head, one older than every row held.
   - The first lands just above that row (its place by time), not at the top; the second at the top; the
     third is not added (`add` returns 2). Both added rows carry "new". What was in view stays in view, to
     the pixel.
   - `listHandle.current()` has `topLetGo: false`; after scrolling far down past 5,000 rows it is `true`,
     and a row newer than the head is then not added.
2. `listHandle.setTopLine({ text: '3 new lines', action: { label: 'Jump to newest', run: () => listHandle.goToHead() } })`.
   - The line at the top of the list reads it with the button; the rows do not move. `setTopLine(null)`
     gives back "Newest end of the range (…)". A loading or failed walk at the top has priority over it.
3. Switch the page's density to compact (the page's control or `data-density`).
   - Rows are visibly tighter (about 18 px instead of 24) in Lines and in Table; switching back restores them.
4. On `A&range=6h` (relative) let rows load, then switch the fake to failing (`&fake=failing&fail=http500`
   through the dev panel) and press Refresh.
   - The rows stay; the top line reads "As of <time>: could not refresh. The agent answered with an error …"
     with Retry. Changing the free text instead shows no old rows.
5. Rows that share a millisecond with a neighbour.
   - The six digits below the millisecond are dimmer; the times read as one aligned column.
6. Open a record, then open another from its "Around" view.
   - The list's highlight (cursor bar) moves to the newly opened record when it is held, and goes when it
     is not.
7. The `?` sheet of shortcuts lists the list's keys (arrows, Page keys, Home/End, Enter, Right/Left,
   Shift+F10, Ctrl+C) under the list.

## 11. Replacing the head, live at a high rate, the steady view, the top line

`L` is as in section 10, with a relative range for live: `BASE/?v=1&fake=live&range=6h&w=in,resource.attributes.service.name,checkout`
(no `fakenow`: live needs the clock to move). The fake writes about one line every 2 s, far below the rate
of head mode (about 80 to 250 lines a second), so `replaceHead` is driven from the console:
`const { listHandle } = await import('/src/features/list/index.ts')` and
`const { rowsStore } = await import('/src/state/rows.ts')`.

1. Replacing the head. On `L` at the head, take a page of the rows held and make two newer rows from the
   newest one (ids `new-1`, `new-2`, times 1 and 2 ns newer), then
   `listHandle.replaceHead([new2, new1, ...rows.slice(0, 300)])`.
   - It returns `true`. The list holds 302 rows, `new-2` on top; both new rows carry "new", the others do
     not. The count reads "302 rows loaded".
   - Scroll down past row 300: the next rows load from the oldest of the page, with no gap (the times keep
     going down, no repeated row).
   - From further down (scrolled 1,000 rows, `anchor` in the address): `replaceHead` takes the view to the
     top, and `anchor` leaves the address. A cursor (keyboard) on a row the page holds stays; on a row it
     does not hold it goes. The open record stays open; its bar shows only when the page holds its row.
   - With "Oldest first" it returns `false` and nothing changes.
2. Live in head mode uses it (unit tests in `features/live/poller.test.ts` carry it; the fake cannot reach
   the rate). In the console, the top line's words while live are unchanged: "Up to date as of …", "N new
   lines" with "Show".
3. The steady view while live inserts rows above it. On `L`, scroll down to read older lines and leave it
   for five minutes, acting on the tab at least every 20 s (an idle window is hidden and stops live).
   Every 10 s, note the row under a fixed point of the list and its distance from the list's top edge
   (`getBoundingClientRect`).
   - The same row stays under the point. Its distance stays within a quarter of a pixel of where it
     started (a device pixel at the screen's scale), and does not creep: a walk before the fix found 0.12 px
     more per inserted row, a pixel every 20 s.
   - The toolbar above the list never wraps to a second line, also when the count grows "(at most 5,000
     are held)" or the list is narrow (record panel open, or `narrow.html?width=700`).
4. The top line is not a live region. Read the page's tree (or inspect the line at the top of the list).
   - The line has no `role="status"` and no `aria-live`. While live, a screen reader hears only "N new
     lines" (the shared announcer), not the "Up to date as of …" heartbeat.
5. The top line says what is true. On `L`, let live add rows for a minute, then pause (button or `p`).
   - The top line reads "Newest lines loaded: up to <time of the newest row>", not "Newest end of the range
     (<the range's end>)". Before live added anything newer than the range's end it still reads "Newest end
     of the range (…)".
6. No blank list while the same question refreshes. On `L` press "Refresh" (or on `A&range=6h&fake=slow`).
   - The rows stay on screen until the new answer arrives, then are swapped; the list is never empty in
     between. The bottom line says "Loading…" meanwhile.
   - Changing the free text instead empties the list until its answer arrives: old rows never show under
     new conditions.
7. Escape then Enter. Put the cursor on a row with Down, open a value's menu with Shift+F10, press Escape
   and Enter right after it.
   - The menu closes and the record of the cursor's row opens: the Enter is not lost.


## Usability pass 2: the place in time

1. Open `BASE/?v=1&fakenow=1796020496789&range=6h&zone=utc`, "Go to time" an instant inside the range.
   - A thin line "HH:MM:SS is here" (the time in the zone and precision of the page) sits where the instant
     lies, above the rows of that instant when newest first, and in the same place oldest first. It is not a
     row: the cursor skips it, it is not counted in "N rows loaded", and it is not copied or downloaded.
2. Add a condition, edit it, remove it, change the text.
   - Each time the list opens at the same time, with its line; the address keeps `anchor=t:…`.
3. Scroll down a few rows, then add a condition.
   - The list opens at the time of the row that was at the top (the row itself may not match any more).
4. Narrow the range to one that holds the time, then to one that does not.
   - The first keeps the place; the second opens at the start of the range.
5. Refresh (a relative range resolved again) returns to the start; so does a change of order by the
   address alone (the order buttons keep the row at the top).
