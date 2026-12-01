# List

The list of records (design 3.5): lines and table, both orders, loading at both ends by row identity, at
most 5,000 rows held, the place in the address, the line of a rare search, click, selection and copy, the
value menu, the keyboard. The conventions are in `README.md` (`BASE`, `fakenow`, the own server and tab).

`A` below is `BASE/?v=1&fakenow=1796020496789`. Add `&zone=utc` where a step compares times.

## 1. Lines

1. Open `A&range=6h`.
   - Each row reads: time with milliseconds, a level mark (colour and letter), the service, the message.
     Above the list: "Lines | Table", "Newest first | Oldest first", "Wrap", "200 rows loaded", and
     "times in UTC…". At the top of the list: "Newest end of the range (…)".
   - Rows of the map-body services (no text message) show `name=value` pairs: the body's leaves first
     (`msg=`, `user.name=`, …), then attributes (`code.function=`, …), as many as fit; a `+N` at the end
     when some did not fit. Names are grey, values plain.
   - Rows that share a millisecond with a neighbour show nine digits after the second; others show three.
   - Some rows carry a small boxed `o` or `i` after the time; hovering it says the record is ordered by
     its observed or received time.
2. Click "Wrap".
   - Long messages (error rows with stack traces; search with `&q=exception`) show at most three lines.
     The rows below move down without a jump of the view; rows above the view do not shift what you see.
   - Click "Wrap" again: one line per row. Reload: the choice is kept (browser storage).
3. Open `A&range=6h&q=timeout`.
   - Every "timeout" in messages is marked (yellow with an underline). With `&qs=all`, values of pairs
     and the service are marked too.

## 2. Scrolling far in both directions, and the bound

1. Open `A&range=24h`. Scroll down steadily (mouse wheel or the scrollbar), for a long way.
   - New rows appear before the end is reached; there is never a blank stretch longer than a moment.
   - The count above the list grows by 200 at a time. Past 5,000 it stays at 5,000 and reads "(at most
     5,000 are held)". The scrollbar thumb does not jump while you scroll, and the rows under the pointer
     do not move when rows far above are let go.
   - At the top of the list a line reads "Rows here were let go; they load again as you scroll."
2. Scroll back up all the way.
   - Rows load again above the view as you near the top, 200 at a time, and the view does not jump when
     they arrive. At the very top "Newest end of the range (…)" returns.
3. Drag the scrollbar thumb quickly to the bottom and back to the top.
   - Nothing freezes. The rows load at the end you stop at.
4. Open `A&range=2h` and scroll to the very bottom.
   - The last line reads "Oldest end of the range (…)" and loading stops.

## 3. The place in the address

1. Open `A&range=24h`, scroll down about 1,000 rows and stop.
   - Within half a second the address gains `anchor=<id>` (the id of the row at the top). The browser's
     history does not grow (Back leaves the page or returns to the previous question).
2. Copy the address into a new tab (or reload).
   - The list opens with that same row at the top, rows above it can be scrolled to, and nothing jumps
     when they arrive.
3. Scroll back to the very top.
   - `anchor` leaves the address.
4. Open `A&range=24h&anchor=t:1796010000000000000`.
   - The top row is the newest row at or before that instant; scrolling up shows newer rows.
5. Type a free text in the query bar (or add a condition) after scrolling down.
   - The list returns to the newest end, `anchor` leaves the address. Back restores the earlier question
     and the list opens where you were.
6. Click "Oldest first" while scrolled down.
   - The row that was at the top stays at the top; the rows below it are now newer ones.
7. Open a link with a made-up row id: `A&range=24h&anchor=1796010000000000000.3.0`.
   - A note says the record of this link no longer exists and the list opens where it was.

## 4. A rare search, slow, busy and failing

1. Open `A&range=1795761296-1796020497&q=out%20of%20memory%3A%20killing%20worker%20999&fake=slow`.
   - At the bottom a line reads "Searched back to <time>, N found; about … left" with "Stop", and the
     time moves back about once a second.
   - "Stop" turns it into "Stopped: searched back to …" with "Continue". "Continue" goes on.
   - After 20 seconds of server time it reads "Paused after 20 s of server time: …" with "Continue", and
     it does not go on by itself, also when you scroll.
2. Open `A&range=6h&fake=busy`.
   - The bottom line reads "Waiting: the plugin is busy (attempt 1)", then the rows arrive.
3. Open `A&range=6h&fake=failing`.
   - The first page arrives; scrolling to the end shows "Could not load more rows: The agent answered HTTP
     500 …" with "Retry". The rows already shown stay.
4. Open `A&range=6h&fake=failing&fail=unreachable`.
   - No rows; the line says the agent cannot be reached, with "Retry". No rows of an earlier question show.
5. Open `A&range=1795761296-1796020497`.
   - Above the list: "Rows may be missing: N files could not be read; N files in remote storage could not
     be fetched." (the fake has both).

## 5. Wide records

1. Open `A&range=6h&fake=wide` and scroll quickly for a while.
   - Scrolling stays smooth. Rows draw at once; no row shows hundreds of values.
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
3. Select a part of one message and copy.
   - Only the selected characters are copied.
4. In the table, select across rows and copy.
   - Tab-separated: time, then the shown columns.
5. Right-click a service name in a row.
   - The shared value menu opens at the value: Include, Exclude, Only this, Copy value, Pin, Show as
     column, Open its values. "Include" adds the condition chip. Escape closes the menu and the list keeps
     the keyboard focus.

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
   - The toolbar wraps; rows keep their time, level and service and the message is cut at the edge.
2. Switch to dark colours.
   - Text, marks, the cursor and highlighted text stay readable.
