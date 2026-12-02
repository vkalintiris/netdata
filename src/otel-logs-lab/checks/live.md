# Live

Following live (design 3.8, Q-D23, Q-D25): the control in the frame's `live` area, the list's top line
("Up to date as of …", "N new lines", the high-rate rule, busy and failing), late lines at their place, the
chart's head moving on each update, pause by button and key, the hidden tab, and a tab left open. The
conventions are in `README.md` (`BASE`, the own server and tab).

Live needs the fake plugin's clock to move: no step sets `fakenow`. `fake=live` has 4 services; `checkout`
writes every 2 s, half of it warnings and errors. In every scenario 3 % of records arrive 2 to 55 s late
and 0.5 % more than a minute late.

`L` below is `BASE/?v=1&fake=live&range=15m&zone=utc`; `C` is `L&w=in,resource.attributes.service.name,checkout`.

## 1. The control

1. Open `C`.
   - In the bar's live area: a button with a dot and "Live", pressed, and an "i" mark. Nothing else of live
     is in the bar.
   - The "i" opens three short paragraphs: what live does, that lines more than a minute late are added
     only by "Refresh", and (only without a service filter, open `L` to see it) that following every
     service makes each update heavier.
   - The list's top line reads "Up to date as of HH:MM:SS" and the time moves every 2 to 3 s. Until the
     first new line arrives it adds "· no new lines yet" (a node where nothing is written keeps it).
   - Under the chart: "following live: the chart covers … ; as of …", moving with each update; the
     chart's newest bucket grows; "Matches" grows.
2. Open `BASE/?v=1&fake=live&range=1795761296-1796020497`.
   - Instead of the button: a hollow dot and "Not live: the range is fixed", with an "i" saying what live
     needs. No polling in the network panel.
3. Open `C&order=oldest`: "Not live: oldest first".

## 2. Reading older lines while live

1. On `C`, scroll the list down a few screens and stay there five minutes.
   - The rows under the eyes do not move.
   - The top line turns into "N new lines" with "Show"; N grows. The chart and "Matches" keep moving.
   - The network panel shows `rows` about every 2 s and one `stats` after each.
2. Click "Show": the list is at its head with the new rows marked "new"; the line is back to "Up to date".
3. Look for late lines: rows marked "new" whose time is older than rows above them must sit at their
   place by time, never at the top out of order. The time column reads newest first from top to bottom.

## 3. The high-rate rule

`fake=live` writes about 2 records a second over all services; the rule needs more new lines in one
update than a page (500), or more than 5,000 lines in the last minute plus the time since the last update
(about 80 a second). No fake scenario reaches it; the unit tests show it both ways
(`poller.test.ts`, "the high-rate rule"). Seen against a busy agent (`qp` with its three streams, L3d-a), the top line reads "about N lines a
second: showing the newest 500 at each update; add a filter to follow every line" (N from the times of the
rows of the last pages, a median of five updates), and returns to "Up to date as of …" once a filter or a
quieter time brings the rate down. Scrolled down in that mode, the line reads "Newer lines arrived · …" with
"Show" (no count: each update fetches only a page, so a count would count pages). Between two pages of
that mode the lines that did not fit are not in the list (the top line says so); a filter follows every line.

## 4. Pause and resume

1. On `C`, click "Live": "|| Paused", not pressed; the address has `paused`; the top line is the list's own;
   no more `rows` calls.
2. Wait 20 s, press `p` with the focus on the page: "Live" again; the lines of those 20 s come in at once.
3. In the query bar's text box type `p`: the letter is typed; live does not change.
4. The `?` sheet lists "p: Pause or follow live".

## 5. Hidden tab

1. On `C`, switch to another tab for more than a minute, then back.
   - No calls while away (the counts at `BASE/__fake/counts` do not move).
   - On return: "N seconds without updates; showing now" in the top line for about 10 s; the list is at
     the newest end; then "Up to date as of …".
2. Away for 10 s only: no notice; one update at once.

## 6. Slow, busy and failing plugin

1. `C` with `fake=slow` in the panel: updates about every 5 s (5 × the last answer).
2. `fake=busy`: the top line says "Live: the plugin is busy; asking again" for a moment at each update.
3. `fake=failing&fail=http500`: the top line, in red, "Live: an update failed. The agent answered with an
   error: … Trying again.", then "Live: updates fail. … Trying every N s." with "Retry now"; N grows to 60 s. Back to `live` in the
   panel: "Up to date as of …" within a minute, or at once with "Retry now".

## 7. Narrow page

1. Open `/checks/narrow.html?width=700&url=/?v=1%26fake=live%26range=15m`.
   - The live area shows only the dot (the word is for screen readers) and the "i"; the bar is one row.
   - The list's top line still reads "Up to date as of …".

## 8. A tab left open

1. On `C` at the head, reset the counters (`BASE/__fake/counts?reset=1`), and leave live on for ten
   minutes. Note `rows.first` and `stats.first` per minute (about 25 to 30 each: one update every 2 to 3 s)
   and the JS heap (`performance.memory.usedJSHeapSize`) at the start and the end: it must not keep growing.
   The list never reloads from the start; the row count grows by about 30 a minute up to 5,000.
2. Console: no errors and no warnings from `features/live`.

## 9. Second visit

1. In the services view (no list) with live on: the counts move (see `services.md`, section 9); no `rows`
   is asked. Back to Logs: the list is seeded afresh and live goes on.
2. A refused query (`w=regex,attributes.user.id,(`) while live.
   - The top line reads "Live: waiting, because the agent refuses the query (the query bar says why)." and
     nothing is asked again until the query changes.
3. An agent slower than live's pace: `BASE/?v=1&fake=live-slow&range=15m&main=services` (each answer takes
   3 s), keep acting on the tab, reset the counters first.
   - The counts of `checkout` move about every 18 s (3 s for the answer, then 5 × 3 s); `/__fake/counts`
     shows no aborted `stats` request (`stats.aborted` stays 0) and no `rows`.
   - Back to Logs on the same scenario: the list polls about every 18 s too; the chart's head follows.

## Usability pass 2

1. Live at a high rate with a condition (or text): the top line reads "…; a narrower filter follows every
   line", not "add a filter".
2. While live, the range box names the range ("Last 1 hour") without times, and says "following live" to a
   screen reader; paused, it shows the times again.
