# Live

Following live (design 3.8): the control in the bar, new lines at the head, "N new lines" while reading
below the head, pause by button and key, the adaptive interval, the hidden tab, busy and failing polls,
the cost line, and a tab left open. The conventions are in `README.md` (`BASE`, the own server and tab).

Live needs the fake plugin's clock to move: the steps below do **not** set `fakenow`, except where said.
The fake's records arrive as the real clock moves (about 18 a minute in `default`, 3 % of them 2 to 55 s
late, 0.5 % more than a minute late).

`L` below is `BASE/?v=1&range=15m&zone=utc`.

## 1. The control

1. Open `L`.
   - In the bar, after the time controls: a button "Live" with a dot, pressed (`aria-pressed=true`), and a
     line "new lines every 2 s · chart as of HH:MM:SS".
   - Hovering the button shows: "Following new lines. Click or press P to pause. Lines that arrive more
     than 1 minute late show after a refresh."
   - A grey line: "Following all services reads the newest records of every stream on each poll; a
     condition on services makes it lighter."
2. Watch the list for 30 s without scrolling.
   - New rows appear at the top every few seconds, each marked "new". The view stays at the top.
   - The row count above the list grows. The network panel shows one `otel-logs` request about every 2 s,
     never two at once.
3. Add a condition on a service (value menu on a service name, "Include").
   - The cost line disappears. With an exclusion ("Exclude") instead, it stays.
   - The list reloads for the new question; new rows of that service only follow.
4. Open `BASE/?v=1&range=1795761296-1796020497`.
   - Instead of the button: "Not live: the range is fixed". No polling in the network panel.
5. Open `L&order=oldest`.
   - "Not live: oldest first". No polling.

## 2. Pause and resume

1. On `L`, click "Live".
   - It reads "|| Paused", not pressed; the status line and the cost line go; the address has `paused`.
   - The network panel shows no more polls. The fields panel's opened fields no longer read "Counts as of
     …" (live off: they follow the question). This holds only once the fields panel reads the shared
     `state/live.ts`; until then its counts are never frozen (see the live report).
2. Wait 20 s, then press `p` (focus on the page, not in a text box).
   - "Live" again; within a moment the rows of those 20 s appear at the top at once.
3. Click in the query bar's text box and type `p`.
   - The letter is typed; live does not change.
4. Open a record (click a row) while live.
   - Live goes on; the record panel stays; new rows keep arriving at the top.

## 3. Reading below the head

1. On `L`, scroll the list down a few screens and wait 20 s.
   - New rows do not appear at the top; the view does not move.
   - A button "N new lines" appears in the bar and its number grows.
2. Click it.
   - The list goes to the top, with the waiting rows at the head marked "new"; the button disappears.
3. Scroll down again, wait until the button shows, then scroll back up to the very top by hand.
   - At the next poll the waiting rows go in at the head and the button disappears.

## 4. Late records

1. On `L`, leave live on for 3 minutes, then note the row count and the ids of a few rows marked "new"
   whose time is older than rows above them (late arrivals put at the head).
2. Click "Refresh" in the bar.
   - The list reloads; it holds every row seen before (a few more: those more than a minute late, which
     live does not add).
3. The "Copy link" of the record of a late row opens the same record.

## 5. Hidden tab

1. On `L`, switch to another tab for at least 70 s, then come back.
   - While hidden the network panel shows no polls (check the timestamps afterwards).
   - On return: a line "N seconds without updates; showing now" (or "N minutes"), the list reloads at the
     newest end, the chart's "as of" time moves to now. The line goes away after about 10 s.
2. Switch away for 10 s only, then come back.
   - No notice; one poll at once, then the usual pace.

## 6. Slow, busy and failing plugin

1. Open `L&fake=slow`.
   - The status reads "new lines every 5 s (5 × the last answer)". Polls are about 5 s apart.
2. Open `L&fake=busy`.
   - The status shows "the plugin is busy; asking again" for a moment at each poll, then new rows arrive.
3. Open `L&fake=failing&fail=http500`.
   - The status reads "a poll failed (…500…); trying again", then "polls fail (…); trying every N s" with
     N growing to 60 s. No rows are added. Switch to `fake=default` in the panel: live recovers within a
     minute ("new lines every 2 s").
4. Open `L&fake=failing&fail=unauthorized`.
   - "polls fail (…401…)", at the slower pace; no burst of requests.

## 7. Many new lines

The fake's rates (about 18 records a minute in `default`) cannot reach the bounds of 5,000 rows per poll
or behind the button in a walk; the unit tests cover them (`poller.test.ts`, "drops the buffer beyond its
bound" and "pages a full poll"). In the browser, check only the paging of one poll:

1. On `L`, scroll down a screen, pause, wait 15 minutes with the tab visible, resume.
   - One poll brings the rows of those minutes at once: the button reads about "270 new lines".
   - At the head instead, resuming after more than a minute reloads the list at the newest end (the range
     slides), with no button.

## 8. A tab left open

1. On `L` with the fields panel showing one opened field, reset the fake's counters
   (`BASE/__fake/counts?reset=1` in another tab), and leave live on for 10 minutes, at the head.
   - Note: the row count above the list (at most 5,000), the counters from `BASE/__fake/counts`
     (`rows.first` about one per 2 s, plus one list question per minute when the range slides), and the
     tab's memory in the browser's task manager at 1 and 10 minutes (it must not keep growing).
   - Once a minute the list reloads at the newest end and the chart recounts ("chart as of" moves); the
     opened field keeps "Counts as of …" until "Refresh counts" (once the fields panel reads
     `state/live.ts`).
2. Pause, then come back after a minute.
   - No requests while paused (the counters do not move).
3. Console: no errors and no warnings from `features/live`.
