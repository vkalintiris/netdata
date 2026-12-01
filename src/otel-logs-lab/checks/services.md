# Services at a glance

The services view (design 3.11, inventory U43). `BASE` is the development server of the walk. The links
freeze the fake plugin's clock at `fakenow=1796020496789` (2026-11-30 06:34:56.789 UTC). `THREE` stands for
the absolute range `1795761296-1796020497` (three days up to that moment).

Read the console at every step: an error there fails the step. Watch the requests with
`BASE/__fake/counts` (`?reset=1` zeroes them) where a step counts requests.

## 1. The default data set, complete

1. Open `BASE/__fake/counts?reset=1`, then `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&main=services`.
   - The chart, the fields panel and the list are gone; the bar and the query bar stay. "Services" is
     pressed in the header.
   - The heading reads "Services", "Matches" and a plain number (no "in the newest …" once complete), and
     "36 services (one of them: records without a service name)".
   - The line under it reads "counted all 3 days". Amber lines start with "incomplete:" (files that could
     not be read, files only in remote storage). "counting" and "incomplete" never share a line.
   - The table has the columns Service, Records (with ▼), Share, Over time, and a "Show logs" button per
     row. Rows are ordered by Records, largest first.
   - One row reads "no service name" in italics: it is a row like the others, with its count and chart.
   - Each "Over time" cell is a small bar chart; no cell is blank for a service with records.
2. Open `BASE/__fake/counts` in another tab.
   - `stats` has grown by one first request (plus its continuations); `rows` and `fields` have not grown.
3. Compare with the logs view: click "Logs", open the chart's table, then come back with "Services".
   - The services' Records add up to the chart's total (one service per record in the fake).

## 2. Sorting and searching

1. Click "Service" in the header row.
   - The rows are in alphabetical order, ignoring case; "no service name" is last. The header shows ▲.
2. Click "Service" again.
   - Reverse order; "no service name" is still last.
3. Click "Records".
   - Largest first again.
4. Type "pay" in "Search services".
   - Only the services whose name contains "pay" remain; a count "N of 36" shows beside the box.
5. Type "no service".
   - Only the "no service name" row remains.
6. Type "zzz".
   - "No service name contains “zzz”."

## 3. A row into the logs, and back

1. Clear the search. Note the browser's history length (`history.length` in the console). Click "Show logs"
   on the second row.
   - The view is Logs. The query bar has the chip "service.name is <that service>"; the chart and the
     list show only that service. `history.length` grew by one.
2. Press Back.
   - The services view returns, without the condition.
3. On "no service name", click "Show logs".
   - The chip reads "service.name is missing", and the list shows records without a service name.
4. Back to services; with a condition `level is error` added in the query bar, click "Show logs" on any row.
   - Both chips are there: the level condition is kept, the service condition is added.

## 4. A row expanded to its chart by level

1. On the page of 1.1, click ▸ on the first row.
   - Under the row: "<service> by level", the levels present with their letter, name and count, a stacked
     bar chart in the levels' colours, and its own line ("counted all 3 days").
   - The levels' counts add up to the row's Records.
   - `BASE/__fake/counts`: `stats` has grown by one first request (the expanded chart asks its own,
     with the service as a condition).
2. Click ▾.
   - The chart folds; no further `stats` request is sent.
3. Expand three rows, scroll the table.
   - The expanded rows keep their height; rows below them are not drawn over them.

## 5. The slow scenario: filling, stop and continue

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&main=services&fake=slow`.
   - Rows appear as parts arrive, about one per second. The total reads like "1,286 in the newest 4 hours
     of 3 days" and grows. The older part of each small chart is shaded (not counted yet), and the shade
     shrinks.
   - The line reads like "counted the newest 4 hours of 3 days; about 20 s left", with "Stop".
2. Click "Stop".
   - "stopped: counted the newest … of 3 days" with "Continue". The rows and the shading stay.
3. Click "Continue".
   - Counting ends with a plain number, the same as in 1.1.

## 6. The busy and failing scenarios

1. Open the page of 1.1 with `&fake=busy`.
   - The line reads "waiting: the plugin is busy (attempt 1)", then "(attempt 2)", for each part; the
     count ends with the same total as in 1.1.
2. Open it with `&fake=failing`.
   - The first part shows rows; then the line reads "failed: The agent answered HTTP 500: …" with "Retry",
     after the automatic attempts. The rows already counted stay; the total says "in the newest …".
3. Open it with `&fake=failing&fail=unreachable`.
   - No rows; the line reads "failed: The agent cannot be reached." and no number of an earlier scenario
     shows.

## 7. The wide and small data sets

1. Open the page of 1.1 with `&fake=wide`.
   - Six services; the counts and charts read as in 1.1.
2. Open it with `&fake=small&range=6h`.
   - Three services over 6 hours; each small chart has fewer, wider bars.

## 8. Keyboard and themes

1. With the keyboard only: Tab to "Search services", type, Tab to the sort buttons and press Enter, Tab to
   a ▸ and press Enter, Tab to "Show logs" and press Enter.
   - Each works without the mouse; the focus is visible.
2. Switch to dark colours.
   - The table, the small charts, the shading and the level marks read well.
