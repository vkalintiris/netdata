# Chart

The chart of matches over time (design 3.3, and 3.1 for buckets, zones and zoom). Inventory U02 (the
chart's side: zoom by dragging), U04, U10 to U14. `BASE` is the development server of the walk. The links
freeze the fake plugin's clock at `fakenow=1796020496789` (2026-11-30 06:34:56.789 UTC). The default data
set has records in the 72 hours before that moment only. `THREE` stands for the absolute range
`1795761296-1796020497` (three days up to that moment).

Read the console at every step: an error there fails the step.

## 1. By level, complete

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc`.
   - Above the chart: "Matches", then a number (no "in the newest …" once complete), a button "by level ▾",
     a button "Table", and the legend.
   - The legend names each level present with its coloured square, its letter (T, D, I, W, E, F, `?`,
     `–`) and its name, and the count. The counts of the legend add up to the total.
   - The bars are stacked in the levels' colours. The first and the last bar are lighter and have a dashed
     outline (partial: the range starts and ends inside them).
   - Under the chart: "counted all 3 days". Below it, lines in amber that say what they cover:
     "In the counted range: 8 files could not be read (…)" and "In the counted range: 15 files only in
     remote storage could not be fetched". The line above them says how much of the range is counted. The
     words "counting" and "incomplete" never appear on the same line.
   - The time axis reads on the 24-hour clock ("09:00", "12:00"), with the date ("11-28") under the first
     label and under each label that starts a new day.
   - The newest part of the range has a light tint, a dashed line at its older edge and the words "may
     still grow" just right of that line, readable over the bars (the fake's `settled_before` is 24 hours
     before its clock).
2. Hover over a bar.
   - A box shows the bar's time span in UTC, for example "2026-11-29 10:00:00 – 10:30:00 UTC", the count
     of matches, the count per level with its letter, and the notes that apply ("partial: …", "may still
     grow").
   - Hover the first bar: "partial: the range starts inside it".
3. Click "Local" in the time bar.
   - The axis and the hover box show local times; the box ends in "UTC+02:00" (the workstation's zone).
   - The chart asks again (the bars may move by the zone's offset). The total stays the same.

## 2. The slow scenario: filling from the newest end, stop and continue

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&fake=slow`.
   - The whole plot is hatched at first, with "not counted yet". Bars appear from the right (newest) end,
     about one part per second, and the hatched part shrinks from the right.
   - The total reads like "1,286 in the newest 4 hours of 3 days" while counting, and grows.
   - The line reads like "counted the newest 4 hours of 3 days; about 20 s left", with a "Stop" button.
2. Click "Stop" after two or three parts.
   - The line reads "stopped: counted the newest … of 3 days; about … left" with "Continue". The total and
     the hatching stay where they are for a few seconds.
3. Click "Continue".
   - Counting resumes and ends with a plain number and "counted all 3 days". The final number is the same
     as in step 1.1 (same data, same range).
4. Open `…&fake=slow&open=resource.attributes.service.name` (a field open from the start, so its count
   travels in the chart's request). While counting, the line also says "(also the count of the open
   field)" ("(also the counts of the 2 open fields)" for two): Stop and Continue act on the one shared
   request. Without an open field (step 1) the line says nothing of the kind.

## 3. Zoom and back

1. On the page of step 1.1, drag across a few bars in the middle of the plot.
   - The address now has an absolute `range` with the dragged span in whole seconds. The chart and the list
     ask again for that range; the time bar shows it.
   - Clicking without dragging does not zoom (it opens the list; see 6).
2. Press the browser's Back button.
   - The range of step 1.1 returns and the chart shows the three days again.
3. Drag across the whole width.
   - Nothing changes (the selection equals the range).

## 4. By a field

1. Click "by level ▾".
   - A panel with a search box (focused), "level (fixed colours)" first, then fields of few values of the
     range with their level mark and "in N services". Typing filters the list; Enter picks the first.
   - Escape closes the panel and returns the focus to the button.
2. Pick `service.name`.
   - The address has `by=resource.attributes.service.name`. The legend shows the eight services with the
     most matches, numbered 1 to 8, then "other" (with "+") and, if present, "no value" (with "–").
   - The total stays the same as by level.
   - A new `stats` request carries only the timeline (in the development panel or with
     `GET /__fake/counts`).
3. Open the menu of a legend entry (click it).
   - The shared value menu: Include, Exclude, Only this, Copy value, then Unpin, Show as column, Open its
     values. "Include" adds a condition chip for that service; the chart counts again. "Exclude" writes
     `not_in` and the total drops by the entry's count; "Only this" replaces it with `in`.
   - The menu opens from the keyboard too: Tab to the entry, Enter, arrow keys, Enter.
   - "other" has no menu; its "i" mark (reachable with Tab) says it is the values beyond the top eight,
     added together.
4. Beside "by service.name ▾", a group "8 | 16 | 32" with "8" pressed. Click "16".
   - The legend shows sixteen services, numbered 1 to 16 (colours repeat after eight; the numbers tell them
     apart), and "other" is smaller. The chart asks nothing (the request counter does not grow).
   - With "by level" the group is not shown, nor for a field with no counted value at all (step 10.4).
5. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&by=attributes.user.id`.
   - The legend ends with "other", "no value", "values not listed" (with "…") and "not counted" (with "×").
     The "i" of "values not listed" says the values of user.id not among the 200 most frequent are counted
     together and are in the total.
   - The bars are stacked (no note about lines), and the legend's counts add up to the total.
   - Under the chart: "In the counted range: … records in at least … files could not be counted by user.id:
     the field has too many values there".
6. Open the menu of a level in the legend (by level), for example "warn".
   - It offers "This level and above" (not for "fatal", "unknown severity" or "no severity"). Choosing it
     adds the chip "level is at least warn"; the chart counts again with warn, error and fatal.
7. Open `BASE/?v=1&fakenow=1796020496789&range=24h&zone=utc&by=body.tags`.
   - A note says a record can have several values of tags and is counted under each; the series are lines
     over the total, not stacked.

## 5. Buckets and zones over long ranges

The number of bars stays between about 60 and 180 (one bar per 5 px of the chart). Bars longer than an hour
are 2, 3, 6 or 12 hours of the zone's clock, or days, always starting at the zone's midnight.

1. Open `BASE/checks/narrow.html?width=700&height=900&url=/?v=1%26fakenow=1796020496789%26range=90d%26zone=utc`.
   - The chart draws one bar per UTC day (about 91 bars; data only in the last three).
   - Open "Table": each row is a whole UTC day, 00:00:00 to 00:00:00 the next day; the last is marked
     "partial".
2. In that frame, click "Local".
   - The bars are local days. In the table, the row of 2026-10-25 reads
     "2026-10-25 00:00:00 UTC+03:00" to "2026-10-26 00:00:00 UTC+02:00": a 25-hour day, the change of the
     clock included.
3. Open `BASE/?v=1&fakenow=1796020496789&range=90d&zone=utc` with the chart wider than 920 px.
   - The bars are half days (00:00 to 12:00 and 12:00 to 24:00 UTC in the table): about 180 bars.
4. Open `BASE/?v=1&fakenow=1796020496789&range=7d&zone=utc`, then the same in the narrow frame at 700 px.
   - Wide (chart over 840 px): hourly bars (169). Narrow: bars of 2 hours (85), starting at even hours;
     never a jump to 8 day bars.
5. Resize the chart slowly. The window cannot be resized from the walk: open the narrow frame with an
   absolute range (a relative range is live, and its polls count as requests), for example
   `BASE/checks/narrow.html?width=700&height=900&url=/?v=1%26fakenow=1796020496789%26range=1795415697-1796020497%26zone=utc`,
   and change the frame's width from the console (`document.querySelector('iframe').style.width = …`).
   - The plot follows the width at once. `GET /__fake/counts` grows at most once after the resize stops,
     and only when the bar length changes by a real step; moving the width back and forth a few pixels
     asks nothing.
   - Widening keeps the bars while their number stays within 0.4 to 1.2 of the target: 85 bars of 2 hours
     stay at 1,500 px, where a fresh page draws 169 hourly bars.
6. One match on a long chart: open `BASE/?v=1&fakenow=1796020496789&range=7d&zone=utc`, open a record in
   the list, and use "logs of this trace" (or include its `trace_id`), then set the range back to 7 days.
   - The few matching bars are visible: every bar that is not zero is at least two pixels high, also beside
     tall bars in other ranges. Hovering it gives its count (1 or 2).

## 6. The list and the chart point at each other

1. On the page of step 1.1, click a bar.
   - The chart writes `anchor=t:<nanoseconds>`, the bar's end minus one nanosecond (replacing the history
     step). The list opens there and then writes the id of its first row as the anchor; that row's time is
     just before the bar's end.
2. Set the list to oldest first (`order=oldest`) and click a bar.
   - The anchor the chart writes is the bar's start; the list's first row is at or just after it.
3. Open a record from the list.
   - A blue vertical line marks the record's instant on the chart.
4. Hover rows of the list.
   - The line follows the hovered row (the rows store's hovered row, set by the list); when no row is
     hovered it returns to the open record's instant, or goes.

## 7. The table and the CSV

1. Click "Table".
   - A dialog "Matches over time": one row per bar, start and end with the zone's offset, the count, one
     column per series, "partial", "counted" (yes, partly, not yet) and "may still grow".
   - Numbers are plain digits (12345, no thousands separators), to be copied. Above the table: "blank
     cells: not counted yet".
   - Each row has a "list" button: it opens the list at that bar, like a click on the bar, from the
     keyboard. A screen reader hears "Open the list at <start> to <end>".
   - Above the table, "per 10 min (as charted) | per hour | per day" (the bars' own size first): only the
     sizes the bars add up to evenly, in hours and days of the zone of display. "per hour" sums the bars of
     each hour; a first or last hour the range cuts reads "partial"; a day of 23 or 25 hours is one row.
     The CSV follows the table.
2. Click "Download CSV".
   - A file `otel-logs-chart-<after>-to-<before>-by-level.csv` downloads, the times in UTC and readable
     (`2026-11-30T05-00-00Z`), with `-per-hour` or `-per-day` when the table is grouped. Its first line is the header of the
     table; times carry their offset; cells of bars not counted yet are empty. Without a download dialog:
     wrap `URL.createObjectURL` and `HTMLAnchorElement.prototype.click` from the console to read the blob
     and skip the click.
3. In the slow scenario, open the table while counting.
   - Bars not yet counted read "not yet" and their numbers are empty, not 0.

## 8. Live

1. Open `BASE/?v=1&range=15m&zone=utc&fake=live` (no `fakenow`: live needs the clock to move). A relative
   range is live unless paused.
   - Under the chart: "counted all 15 minutes" (always the range asked, even when the slid window is a few
     seconds longer), then "following live: the chart covers <start> – <end> UTC; as of <time>". The end
     and "as of" move forward at each poll of the live feature (every few seconds), never stuck for
     minutes.
   - The "following live" line shows only once the whole range is counted; while counting, the line above
     says what is counted.
   - New bars appear at the right; bars that left the 15 minutes disappear at the left, whole. The first
     bar may start before the 15 minutes (it is kept whole); the line's start names where it starts.
   - The total is a plain number for the range the line names, and grows as records arrive.
2. Pause live.
   - The line reads "live paused: the chart covers …" with its last "as of"; nothing moves.

## 9. Failing, busy, themes, narrow

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&fake=failing`.
   - The first part shows. Then the line reads "failed: The agent answered with an error: … ; counted the newest
     … of 3 days" with "Retry". The total keeps "N in the newest … of 3 days".
2. Add `&fail=bad_request`.
   - The line reads "failed: …simulated refusal…"; the plot is hatched whole; the total reads "no count".
3. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&fake=busy`.
   - The line reads "waiting: the plugin is busy (attempt 1)", then "(attempt 2)", and the count goes on.
4. Switch to dark and back to light.
   - Axes, grid, hatching and labels are readable in both; the level colours stay the same.
5. Open `BASE/checks/narrow.html?width=700&height=900&url=/?v=1%26fakenow=1796020496789%26range=THREE`.
   - The chart fits the 700 px frame without a horizontal scroll bar; the header wraps; the hover box stays
     inside the frame.

## 10. Long counts, summer time, many values, the keyboard

1. Open `BASE/?v=1&fakenow=1796020496789&range=90d&zone=utc&fake=long`.
   - The bars fill from the right, part by part; the total equals the legend's sum at every moment and
     reads "N in the newest D of 90 days"; the line says the same part and the time left.
   - After 20 s of server time: "counted the newest 82 of 90 days; waiting after 20 s of server time; about
     2 s left" with "Continue". No "following live" line yet. Continue ends with "counted all 90 days".
2. Summer time ends: `BASE/?v=1&fakenow=1793016000000&range=1792756800-1793016000` (local zone, Athens).
   In the table, the bar "2026-10-25 03:30:00 UTC+03:00" to "2026-10-25 03:00:00 UTC+02:00" is a
   30-minute bar; every row names its own offsets.
3. Summer time begins: `BASE/?v=1&fakenow=1774872000000&range=1774612800-1774872000`. The bar
   "2026-03-29 02:30:00 UTC+02:00" to "2026-03-29 04:00:00 UTC+03:00" is a 30-minute bar.
4. `BASE/?v=1&fakenow=1796020496789&range=1795761296-1796020497&zone=utc&by=attributes.request.id`
   (cannot be counted in the busy services): the legend is "no value" and "not counted", which add up to
   the total; the issue line names the uncounted records; no "8 | 16 | 32" group.
5. `…&fake=wide&by=attributes.shard`: "values not listed" is a series; the legend adds up to the total.
6. Tab through the chart: the field picker, 8, 16, 32 (each says whether it is pressed), Table, then (past
   the count, which stands after the controls so that its changing width moves none of them) every
   value or level of the legend, and the "i" of each entry that is not a value. The plot itself is hidden
   from screen readers; the table is its accessible form.

## 11. Second visit

1. From the legend, "Only this" (or "Exclude") on `error`, by keyboard or mouse.
   - The focus stays in the chart (on the legend, or on "by …" when the legend is redrawn), never on the
     page's body; Tab goes on from there.
