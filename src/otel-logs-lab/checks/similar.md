# Similar lines

The loaded rows grouped by pattern (design 3.11, inventory U44). `BASE` is the development server of the
walk. The links freeze the fake plugin's clock at `fakenow=1796020496789` (2026-11-30 06:34:56.789 UTC).
`THREE` stands for the absolute range `1795761296-1796020497`.

Read the console at every step: an error there fails the step.

## 1. The default data set

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc` and wait for the list.
   - The bar has a "Similar lines" button. Its tooltip reads "Group the N loaded rows by pattern", N being
     the rows the list holds.
2. Click "Similar lines".
   - A dialog titled "Similar lines among the N loaded rows". Under it: "P patterns among the N loaded rows"
     and how patterns are made.
   - Patterns are ordered by count, largest first. Each shows: the count and "(x% of the loaded rows)", the
     level marks seen (letter and colour), up to three services and "+N more", the pattern in a fixed-width
     font with placeholders (`<num>`, `<hex>`, `<ip>` …), "e.g." and one example line, and the first and
     last time with the zone.
   - Lines like "GET /api/items/4821 200 in 37ms" fall into "GET /api/items/<num> <num> in <num>ms";
     "connection refused to db-3.internal:5432" into "connection refused to db-<num>.internal:<num>".
   - Records with a map body show a pattern of keys: "msg=<*> user.name=<*> …".
   - Stack traces group by their first line.
3. Click a pattern.
   - Below the list: "K rows of the N loaded rows", the pattern, and its rows, each with time, level mark,
     service and line. K is the pattern's count.
   - The address has not changed: no condition was added.
4. Click one of the rows.
   - The dialog closes and the record panel shows that record.
5. Open the dialog again; open the menu of a service name in a pattern.
   - The value menu offers Include, Exclude, Only this, Copy value. "Include" adds a condition (that is the
     value menu, not the pattern).

## 2. More rows

1. Scroll the list down so that it loads more rows, then open "Similar lines".
   - N in the title has grown; the counts follow. While the grouping catches up, the summary may say
     "(updating…)" briefly.
2. With the list near its bound (keep scrolling until it holds about 5,000 rows), open the dialog.
   - It opens without a noticeable pause; scrolling the patterns is smooth.

## 3. The wide data set

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&fake=wide`, wait for the list, open "Similar
   lines".
   - It opens without a noticeable pause even with hundreds of attributes per record.

## 4. Nothing loaded, other views, failures

1. Click "Services" in the header.
   - "Similar lines" is disabled; its tooltip says to switch to Logs.
2. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&fake=failing&fail=unreachable`.
   - The list holds no rows; "Similar lines" is disabled with "No rows are loaded yet."
3. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&fake=slow`, open "Similar lines" while rows arrive.
   - The numbers follow the rows as they load; no error.
4. With `fake=busy`: the dialog groups whatever the list holds once it has rows.

## 5. Keyboard and themes

1. Tab to "Similar lines", press Enter; Tab through the patterns, press Enter on one; Tab to a row and press
   Enter; Escape closes the dialog.
2. In dark colours, the dialog reads well.
