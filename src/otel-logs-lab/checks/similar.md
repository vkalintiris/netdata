# Similar lines

The loaded lines grouped by pattern (design 3.11, inventory U44), a view over the list (`lv=similar`).
`BASE` is the development server of the walk. The links freeze the fake plugin's clock at
`fakenow=1796020496789` (2026-11-30 06:34:56.789 UTC). `THREE` stands for the absolute range
`1795761296-1796020497`.

Read the console at every step: an error there fails the step.

## 1. The default data set

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc` and wait for the list.
   - The bar's tools area has "Similar lines" at a fixed width; its tooltip reads "Group the 200 loaded lines
     by pattern".
2. Note `history.length`, then click "Similar lines".
   - The list is replaced by the view (the chart and the fields panel stay); `lv=similar` in the address;
     `history.length` grew by one; the button is pressed; the focus is in the view.
   - "← Back to the list", the title "Patterns among the 200 lines loaded", "P patterns", the line "The
     lines the list had loaded." with "Load 1,000 more lines", and how patterns are made.
   - Patterns are ordered by count, largest first. Each shows the count and "(x% of the lines loaded)", the
     level marks, up to three services and "+N more", the pattern in a fixed-width font with placeholders,
     "e.g." and one example line, and the first and last time with the zone.
   - Records with a map body show a pattern of keys: "msg=<*> user.name=<*> …".
3. Click "Load 1,000 more lines".
   - Within a second or so the title reads "Patterns among the 1,200 lines loaded"; the line reads "More
     lines give a better sample."; the counts grow; the largest patterns stay first.
4. Click the first pattern.
   - Below the list: "K lines of the N lines loaded", the pattern, "Show these lines in the list", "Close",
     a sentence saying what the button does ("Shows the lines of the range with the condition “body contains
     …”: these, and any other line with those words."), and the lines, each with time, level, service, line.
5. Click one of the lines.
   - The record panel opens on that record; the view stays.
6. Click "Show these lines in the list".
   - The view closes; the chip "body contains <the words>" is added (other conditions stay); a toast says
     "The list shows the lines whose body contains “…”."; `history.length` grew by one.
7. Press Back.
   - The view returns, without the condition, with the sample as large as it was.
8. Click a pattern of field names ("msg=<*> …"), if one is listed.
   - "Show these lines in the list" is disabled, and the sentence says these records have no text message,
     so no condition can pick them: open the lines one by one.

## 2. More lines, up to the list's bound

1. Keep clicking "Load 1,000 more lines".
   - 2,200, 3,200, 4,200, then 5,000; the button goes and the line reads "That is the most the list holds
     (5,000 lines)."; each step takes about half a second; scrolling the patterns stays smooth.
2. Reload the page with `lv=similar` in the address.
   - The view opens without the list before it: it loads its own first 200 lines from the list's end, then
     offers more the same way.
3. Open the page with `range=1796019897-1796020497` (ten minutes), open the view, click "Load … more lines".
   - The line reads "These are all the lines that match in the range." and no button is offered.

## 3. The wide data set

1. Open `BASE/?v=1&fakenow=1796020496789&range=THREE&zone=utc&fake=wide`, wait for the list, open "Similar
   lines".
   - It opens without a noticeable pause even with hundreds of attributes per record.

## 4. Other views, failures

1. Click "Services" in the header.
   - "Similar lines" is disabled; its tooltip says to switch to Logs.
2. Open the view with `&fake=failing&fail=unreachable` and `lv=similar`.
   - "Loading lines failed: The agent cannot be reached." with "Retry".
3. With `&fake=slow`, open the view and load more.
   - "Loading more lines…" with "Stop"; the numbers follow; no error.
4. With `&fake=busy`: the view loads its lines once the plugin answers.

## 5. Narrow, keyboard, themes

1. Open `BASE/checks/narrow.html?width=700&url=/%3Fv%3D1%26fakenow%3D1796020496789%26range%3DTHREE%26zone%3Dutc`,
   open "⋯", click "Similar lines".
   - The view opens in the list's place and reads well at 700 px.
2. Tab to "Similar lines", press Enter; Tab through the patterns, press Enter on one; Tab to a line and press
   Enter; Tab to "← Back to the list" and press Enter (or press the browser's Back).
3. In dark colours, the view reads well.

## 6. Second visit

1. Open similar lines from the list, then "Show these lines in the list" on a pattern.
   - One history step: the view closes and `body contains <text>` replaces the page's own `body contains`
     condition, as the line under the button says. Back returns to the view.
