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
   - Under the chart: "counted all 3 days". Below it, lines in amber that start with "incomplete:", for
     example "2 files could not be read" and "… only in remote storage could not be fetched". The words
     "counting" and "incomplete" never appear on the same line.
   - The newest part of the range has a light tint, a dashed line at its older edge and the words "may
     still grow" (the fake's `settled_before` is 24 hours before its clock).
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
4. With a field open in the fields panel during step 2, the line also says "(also the counts of the open
   fields)": Stop and Continue act on the one shared request.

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
   - The shared value menu: Include, Exclude, Only this, Copy value. "Include" adds a condition chip for that
     service; the chart counts again.
   - "other" has no menu; its tooltip says it is the values beyond the top eight, added together.
4. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&by=attributes.user.id`.
   - The legend ends with "other", "no value" and "not counted" (with "×").
   - Under the chart: "incomplete: … records in … files could not be counted by user.id (the series "not
     counted")".
   - A note says the answer lists at most 200 values of user.id per bar, and the series are drawn as lines
     over a neutral total bar, not stacked.
5. Open `BASE/?v=1&fakenow=1796020496789&range=24h&zone=utc&by=body.tags`.
   - A note says a record can have several values of tags and is counted under each; the series are lines
     over the total, not stacked.

## 5. Buckets and zones over 90 days

1. Open `BASE/?v=1&fakenow=1796020496789&range=90d&zone=utc`.
   - The chart draws one bar per UTC day (about 91 bars; data only in the last three).
   - Open "Table": each row is a whole UTC day, 00:00:00 to 00:00:00 the next day, except the first and
     the last, which are marked "partial".
2. Click "Local".
   - The bars are local days. In the table, the row of 2026-10-25 reads
     "2026-10-25 00:00:00 UTC+03:00" to "2026-10-26 00:00:00 UTC+02:00": a 25-hour day, the change of the
     clock included.
3. Resize the window slowly (or open the narrow page, section 8).
   - The plot follows the width at once. The fake's request counter grows at most once after the resize
     stops, and only when the number of bars changes by a real step; dragging the window edge back and
     forth a few pixels asks nothing.

## 6. The list and the chart point at each other

1. On the page of step 1.1, click a bar.
   - The address has `anchor=t:<nanoseconds>`, the bar's end minus one nanosecond. The list opens there
     (when the list feature reads `anchor`).
2. Set the list to oldest first (`order=oldest`) and click a bar.
   - The anchor is the bar's start.
3. Open a record from the list.
   - A blue vertical line marks the record's instant on the chart.
4. Hover rows of the list.
   - The line follows the hovered row, when the list calls the chart's `setHoveredRow` (or the shared
     store gains a hovered row). Without that, only the open record is marked.

## 7. The table and the CSV

1. Click "Table".
   - A dialog "Matches over time": one row per bar, start and end with the zone's offset, the count, one
     column per series, "partial", "counted" (yes, partly, not yet) and "may still grow".
   - Each row has a "list" button: it opens the list at that bar, like a click on the bar, from the
     keyboard.
2. Click "Download CSV".
   - A file `otel-logs-chart-<after>-<before>-by-level.csv` downloads. Its first line is the header of the
     table; times carry their offset; cells of bars not counted yet are empty.
3. In the slow scenario, open the table while counting.
   - Bars not yet counted read "not yet" and their numbers are empty, not 0.

## 8. Failing, busy, themes, narrow

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&fake=failing`.
   - The first part shows. Then the line reads "failed: The agent answered HTTP 500: … ; counted the newest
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
