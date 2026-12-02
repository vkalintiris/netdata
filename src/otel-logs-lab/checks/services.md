# Services at a glance

The services view (design 3.11, inventory U43). `BASE` is the development server of the walk. The links
freeze the fake plugin's clock at `fakenow=1796020496789` (2026-11-30 06:34:56.789 UTC). `THREE` stands for
the absolute range `1795761296-1796020497` (three days up to that moment).

Read the console at every step: an error there fails the step. Watch the requests with
`BASE/__fake/counts` (`?reset=1` zeroes them) where a step counts requests.

## 1. The default data set, complete

1. Open `BASE/__fake/counts?reset=1`, then `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&main=services`.
   - The chart, the fields panel and the list are gone; the bar and the query bar stay. "Services" is
     pressed in the header. The bar's tools area shows "Similar lines" (disabled here) and "Download".
   - The heading reads "Services", "Matches" and a plain number (no "in the newest …" once complete),
     "Errors" with its number and "(12% of the matches)", and "36 services (one of them: records without a
     service name)".
   - Two lines: "Records: counted all 3 days" and "Errors: counted all 3 days". Amber lines start with
     "incomplete:" and show once (under Records), not again under Errors. "counting" and "incomplete"
     never share a line.
   - The table has the columns Service, Records (with ▼), Share, Errors, Error share, Over time, and a
     "Show logs" button per row. Rows are ordered by Records, largest first.
   - One row reads "no service name" in italics: it is a row like the others, with its counts and chart.
   - Each "Over time" cell is a small bar chart with the errors in red at the foot of each bar.
2. Open `BASE/__fake/counts` in another tab.
   - `stats` has grown by two first requests (records by service, and the same under "level is at least
     error") plus their continuations; `rows` and `fields` have not grown.
3. Press `v` (or click "Logs"), wait for the chart, then press `v` again.
   - The chart's total equals the services' Matches; its error and fatal counts add up to Errors.

## 2. Sorting and searching

1. Click "Service" in the header row.
   - Alphabetical order, ignoring case; "no service name" is last. The header shows ▲. The address has
     `ss=name&sd=asc`.
2. Click "Service" again.
   - Reverse order; "no service name" is still last.
3. Click "Records", then "Errors", then "Error share".
   - Largest first each time, with ▼ on the column; `aria-sort` follows. (The two error orders are not in
     the address yet: a reload returns to the order by records or name.)
4. Click into "Search services" and type "pay".
   - Only the services whose name contains "pay" remain; "1 of 36" shows beside the box; the address has
     `sq=pay`. Reload: the search and its result stay.
5. Type "no service", then "zzz".
   - Only the "no service name" row; then "No service name contains “zzz”."

## 3. A row into the logs, and back

1. Clear the search. Note `history.length`. Click "Show logs" on the second row.
   - The view is Logs; the chip "service.name is <that service>"; `history.length` grew by one.
2. Press Back.
   - The services view returns as it was, without the condition.
3. On "no service name", click "Show logs".
   - The chip reads "service.name is missing".
4. Back to services; with a condition `level is error` added in the query bar, click "Show logs" on any row.
   - Both chips are there.

## 4. A row expanded to its chart by level

1. On the page of 1.1, `__fake/counts?reset=1`, then click ▸ on the first row.
   - Under the row: "<service> by level", the levels present with letter, name and count, a stacked chart in
     the levels' colours, and its own line ("counted all 3 days") without repeating the page's issue lines.
   - The levels' counts add up to the row's Records; error plus fatal equal its Errors.
   - `__fake/counts`: `stats` has grown by one first request (the service as an added condition).
   - The address has `sx=<service>`; a reload keeps the row expanded.
2. Click ▾.
   - The chart folds; no further `stats` request is sent; `sx` is gone.
3. Expand three rows quickly, scroll the table.
   - All three stay expanded (`sx` lists them); rows below are not drawn over them.

## 5. Counts that build up: slow, and 90 days

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&main=services&fake=slow`.
   - While counting every number is grey and italic: records and errors end in "+", shares start with "≈".
     The text beside the search says "grey numbers are not final". The older part of each small chart is
     shaded.
2. Click "Stop" on the Records line.
   - Both counts stop: "stopped: counted the newest … of 3 days" with one "Continue". The rows stay grey.
3. Click "Continue".
   - Counting ends; the numbers turn plain and equal those of 1.1.
4. Open `BASE/?v=1&fakenow=1796020496789&range=90d&zone=utc&main=services&fake=long`.
   - The totals grow and the time left falls; after about 20 s both lines read "paused after 20 s of work on
     the agent; Continue counts the rest", with one Continue (on the Records line).
   - Continue finishes both; the rows add up to Matches.

## 6. The busy and failing scenarios

1. Open the page of 1.1 with `&fake=busy`.
   - Both lines read "waiting: the plugin is busy (attempt 1)", then "(attempt 2)"; the totals end as in 1.1.
2. Open it with `&fake=failing`.
   - The first part shows rows, grey; then both lines read "failed: The agent answered with an error: …" with
     "Retry". The counted rows stay grey; the total says "in the newest …".
3. Open it with `&fake=failing&fail=unreachable`.
   - No rows; "no count" and "…" for Errors; "failed: The agent cannot be reached."

## 7. The wide and small data sets

1. Open the page of 1.1 with `&fake=wide`.
   - Six services; the counts and charts read as in 1.1.
2. Open it with `&fake=small&range=6h`.
   - Three services over 6 hours; each small chart has fewer, wider bars.

## 8. Narrow, keyboard, screen reader, themes

1. Open `BASE/checks/narrow.html?width=700&url=/%3Fv%3D1%26fakenow%3D1796020496789%26range%3DTHREE%26zone%3Dutc%26main%3Dservices`.
   - The table drops Share and Over time; Service, Records, Errors, Error share and Show logs fit. The tools
     sit in the "⋯" menu, which holds "Similar lines" (disabled) and "Download"; Download opens its dialog.
2. With the keyboard only: Tab to "Search services", type, Tab to the sort buttons and press Enter, Tab to
   a ▸ and press Enter, Tab to "Show logs" and press Enter.
   - Each works without the mouse; the focus is visible.
3. With a screen reader (or the accessibility tree): the numbers are not a live region; when both counts end,
   the page says once "Services counted: 36 services, … records, … errors." Each "Show logs" names its
   service; each ▸ says "Show the chart by level of <service>".
4. Switch to dark colours.
   - The table, the small charts with their red feet, the shading and the level marks read well.

## 9. Second visit

1. Sort by "Error share", then by "Errors".
   - The address has `ss=errorShare` (or `ss=errors`) with `sd`; a reload and a copied link keep the order.
2. On `?fake=live&range=15m&main=services`, wait 10 s.
   - The records and errors columns move every few seconds (checkout up and down by a few as the window
     slides); `/__fake/counts` shows only `stats` calls, two every update, no `rows`.
   - The live button's name says "Live: the counts follow new records. Press to pause (P)."

## Usability pass 2

1. On a wide window, the column above the small charts reads the range's start and end (`05:12 … 11:12`, with
   the month and day when the range spans days), aligned with the charts below.
2. Expand a row: its chart by level has the start and end times under it, the end with its zone.
