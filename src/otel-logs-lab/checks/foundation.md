# Foundation

The frame, the parts module, the address and the fake plugin. `probe=1` shows the foundation's own slot
contents, also when features fill the slots.

## 1. The page and its regions

1. Open `BASE/?v=1&probe=1&fakenow=1796020496789&range=1795761296-1796020497`.
   - You see, top to bottom: the bar (presets, zone, window, "Copy link"), the query bar, the chart line,
     the fields panel on the left and the list on the right, and the fake plugin's panel at the bottom.
   - No record panel is shown.
   - The console has no errors.
2. Click the colours button at the top right: an icon apart from "Logs | Services". Hover it: it says
   "Colours: …". It cycles light, dark, then as the system.
   - The colours change. All text stays readable. The level marks keep their colours and letters.
   - "As the system" follows the system's light or dark setting again, also after a reload.
3. Open `BASE/checks/narrow.html?width=700&url=%2F%3Fv%3D1%26probe%3D1%26fakenow%3D1796020496789%26range%3D1795761296-1796020497`
   (the lab in a 700 px frame; the browser window need not be resized).
   - The fields panel is gone from the left and a "Fields" button is in the header. Clicking it opens the
     fields as a drawer on the left, with the field names. Escape closes it.
   - Clicking a row opens the record over the list, filling it. "Close" returns to the list.
   - Nothing runs off the right edge except the list's long lines, which scroll inside the list.
4. Open the same page with `width=1100`.
   - The fields panel is back on the left, and a record opens beside the list.

## 2. Parts arrive and add up

1. Open `BASE/?v=1&probe=1&fake=slow&fakenow=1796020496789&range=1795761296-1796020497`.
   - The chart line first reads "loading", then "counting: covered N%, about N s left". The parts count and
     the total grow about once a second.
   - The total only grows. It ends at the same number as with the default scenario (step 3 of this
     section), and the state reads "incomplete: …" with the issue kinds (the data has failed and remote
     files).
2. While it counts, click "Stop".
   - The line reads "stopped; covered N%". The numbers stop growing. "Continue" resumes from there.
3. Open the same link without `fake=slow`.
   - It finishes within a few seconds with the same total as step 1.
4. In the list, look at rows that share a millisecond.
   - Those rows show nine digits after the second. The first row shows the zone (`UTC+…` or `UTC`).

## 3. A changed question

1. With the slow link of section 2 open and still counting, type `timeout` in the free-text box and press
   Enter.
   - At once the total is blank, or a new number from zero; it never shows the old total again. The line
     reads "loading", then counting again.
   - In the network panel, or by the timing, the old stats request is cancelled.
2. Press the browser's Back button.
   - The free text is empty again, and the chart asks again.

## 4. The address

1. Open `BASE/?v=1&probe=1&fake=small&fakenow=1796020496789&range=1795761296-1796020497&w=in%2Cresource.attributes.service.name%2Ca!%2Cb%2Csay+%22hi%22%2C%C3%BCn%C3%AF&w=not_in%2Cattributes.user.id%2C!0&q=a+%26+b+%23c`.
   - Chips read "service.name is one of a,b, say "hi", ünï" and "user.id is set". The free text reads
     `a & b #c`.
   - Hovering a chip shows the full path.
2. Reload the page.
   - The same chips and text.
3. Click "Copy link".
   - The link shown has `range=<seconds>-<seconds>`, and the other parameters are unchanged.
   - With `fakenow`, a relative range ends at the frozen moment, so the fake has data for it.
4. Click the `15m` preset, then "Copy link" again.
   - The range in the link is now absolute (two numbers), not `15m`.
5. Open `BASE/?v=9&probe=1&fake=small&range=yesterday&w=bogus`.
   - A yellow notice says parts of the address could not be read (a newer page; the range; the condition).
     The page still works with the defaults.

## 5. Busy and failures

1. Open `BASE/?v=1&probe=1&fake=busy&fakenow=1796020496789&range=1795761296-1796020497`.
   - The chart line briefly reads "waiting: the plugin is busy (attempt 1)" or "(attempt 2)", then
     counting, then done. The parts' retries do not all happen at the same moment.
2. Open the same link with `fake=failing`.
   - The first part arrives (a total is shown). Then the line reads "failed: The agent answered with an error:
     simulated failure …" with a "Retry" button. The total from the first part stays. After a while it
     retries by itself.
3. In the bottom panel, choose `failing`, then each "every call" kind in turn.
   - `unreachable`: "failed: The agent cannot be reached."
   - `unauthorized`: "failed: The agent did not accept the token of this page: it may have expired." (the
     real agent's answer to a token it does not accept); `no_token`: "failed: The agent asks for a token, and
     this page has none."; `forbidden`: "failed: The agent did not accept the token of this page: it may have
     expired." No line names a status code.
   - `handler`: "failed: The plugin could not answer: function handler error: …", with "Retry" and
     no retry by itself (the plugin's own error will not pass when asked again).
   - `timeout`: "failed: The agent timed out waiting for the plugin."
   - `not_json`: "failed: The agent answered with something that is not JSON."
   - `bad_request`: "failed: simulated refusal of the first condition (at /query/where/0)", with no retry
     by itself.
   - Each time, no part shows a number from an earlier scenario.

4. Open `BASE/__fake/counts?reset=1`, then `BASE/?v=1&probe=1&fake=failing&fail=http500&fakenow=1796020496789&range=1795761296-1796020497`,
   and wait 30 seconds.
   - The list reads "failed: The agent answered with an error …" with Retry.
   - `BASE/__fake/counts` shows `stats.first` at 5, and `rows` and `fields` at 5 or 6 (strict mode may add
     an aborted first request). After ten more seconds, the numbers have not grown: automatic retries stop
     after five attempts.

## 6. Values, menus and the record

1. Open `BASE/?v=1&probe=1&fakenow=1796020496789&range=1795761296-1796020497&open=resource.attributes.host.name`.
   - The fields panel shows "host.name" with counts and a "no value" line.
2. Click a host value, then "Include".
   - A chip "host.name is n…" appears. The address gains `w=in,...`. Back removes it.
3. Click a field name in the list of fields, then "Pin" or "Open its values".
   - The address changes and Back does not undo it (only questions add history steps).
4. Click a row of the list.
   - The record panel opens on the right with the record. "Close" closes it.
5. Open `BASE/?v=1&probe=1&fake=small&fakenow=1796020496789&rec=1788000000000000000.0.0`.
   - The record panel says "This record no longer exists."
6. Open a row's record (step 4), then press "Previous" and "Next" in the record panel.
   - The record moves to the neighbouring loaded row, and the address's `rec` follows. "Previous" is
     disabled on the first row.
7. The fields panel's first line reads "… · 50 loaded rows" once the list has loaded.

## 7. Services at a glance

1. Click "Services" in the header.
   - The chart, fields, list and record give way to the services view: a table of service names and counts.
     The bar and the query bar stay. The address gains `main=services`, and Back does not undo it.
2. Click "Logs".
   - The logs view returns.

## 8. One `stats` request per question

1. Open `BASE/__fake/counts?reset=1`, then
   `BASE/?v=1&probe=1&fakenow=1796020496789&range=1795761296-1796020497&open=resource.attributes.host.name&open=level`,
   and wait until the chart and both opened fields read complete or incomplete.
   - `BASE/__fake/counts` shows `"stats":{"first":1,…}`: the chart and both fields were served by one
     request (its continuations are counted apart).
2. In the fields panel, open one more field (its menu, "Open its values").
   - `stats.first` is now 2: the new field asked with a request of its own.
3. Click the `24h` preset.
   - `stats.first` grows by exactly 1: the new question asked the chart and the three fields together.
4. Open `BASE/__fake/counts?reset=1`, then the link of step 1. When it has loaded, type `timeout` in the
   free text and press Enter, and wait for the chart.
   - `fields.first` did not grow with the text: the names are asked once per range and service conditions.
     (In development builds React's strict mode may show 2 for the first load: the first request is aborted.)

## 9. The shared pieces of round 4

1. Open `BASE/?v=1&probe=1&range=nonsense&fakenow=1796020496789`.
   - The notice says a part of the address could not be read, with a "Dismiss" button.
   - Click a row of the list (it writes the list's anchor or the record): the notice stays.
   - Click "Dismiss": it goes. Press Back, then Forward: it comes back, because that address is read again.
2. Open `BASE/?v=1&fake=drift&fakenow=1796020496789&range=1795761296-1796020497`.
   - The fake plugin's panel at the bottom shows "Drift in stats …" (and in the other operations that were
     asked), naming `unexpected_member` and `complete`. The page still shows its data.
   - Switch the scenario back to `default`: the drift lines go once each operation answered well.
3. Open `BASE/?v=1&fake=empty&fakenow=1796020496789`.
   - The chart's total reads 0 and the list has no rows. Nothing fails, and the console has no errors.
4. Open `BASE/?v=1&lv=nonexistent&fakenow=1796020496789&range=1795761296-1796020497`.
   - The list shows as usual: a view over the list replaces it only when a feature offers that view.
5. Open `BASE/checks/narrow.html?width=700&url=%2F%3Fv%3D1%26fakenow%3D1796020496789%26range%3D1795761296-1796020497`.
   - The "Fields" button opens the drawer and Escape closes it, as before (the drawer is now controlled by
     the frame's state).
6. On the page of step 4, press Tab from the address bar until the focus enters the page.
   - No region container takes the focus with Tab: regions take it only from `focusRegion` (they have
     `tabindex="-1"`), so the order of controls is unchanged.

## 10. Round 5: the page as a whole

1. Open `BASE/?v=1&fakenow=1796020496789&range=1795761296-1796020497`.
   - The bar is one row 44 px high. Clicking presets, "Copy link" and the like never makes it two rows.
   - Scroll the list and the fields to their ends, open a record and press "Around this record". The
     window itself never scrolls; only the regions do. In the console, `document.documentElement.scrollHeight`
     equals `innerHeight`.
2. In the narrow frame (section 1, step 3), the bar stays one row. What does not fit is cut at its end,
   never drawn over other buttons; tools a feature puts in the `tools` slot sit in the "⋯" menu.
3. Open a record from the list, press "Around this record", then use Back twice. The first Back closes
   "around" and the second closes the record. Forward opens the record again. Opening a record and then
   pressing its "Close" goes back in the history: Forward opens it again.
4. Drag the handle between the fields and the list, or focus it with Tab and press → (Shift+→ for larger
   steps), Home and End. The width stays within 200 to 640 px and is kept after a reload. Do the same with the
   handle left of an open record.
5. Click a level chip of the chart's legend, then "This level and above". The query reads "level is at
   least warn" (`w=gte,level,warn`).
6. Open `BASE/?v=1&fake=long&range=90d&fakenow=1796020496789`.
   - The chart counts for about 20 s, saying "about N s left" with N going down roughly in step with the
     time.
   - It then stops at "waiting after 20 s of server time" with "Continue". Continue finishes the count
     ("counted all 90 days").
7. Open `BASE/?v=1&fake=live&range=15m&w=in,resource.attributes.service.name,checkout` (no `fakenow`) and
   follow live. A new `checkout` line arrives every two seconds or so, about half of them warnings and
   errors.


## 11. Round 10: the cleanup of the shared side

1. Open `BASE/?v=1&fakenow=1796020496789&range=1795761296-1796020497&w=gte,level,warn&w=in,resource.attributes.service.name,checkout&main=services`.
   - The Errors column and an expanded `checkout` show numbers; nothing is refused (no "refused" line, a
     clean console). The errors of `checkout` equal the chart's `error` plus `fatal` for that service on the
     logs view (chart by level).
   - Expand a service other than `checkout`: it counts zero at once and asks nothing (`GET /__fake/counts`
     does not move).
2. Open `BASE/?v=1&fake=live&range=15m&main=services` (no `fakenow`) and keep acting on the tab. Within a
   minute the Errors column of `checkout` moves.
3. On the default page, scroll the list down a few pages, then open "Similar lines" (tools) and close it, and
   open a record's "Around this record" and close it.
   - While a view is open the fields panel keeps its rows (it never says "No rows are loaded yet"), and Tab
     from the view never lands in the list.
   - On closing, the list shows the same rows at the same place, to the pixel, without loading again.
4. Open the value menu of a value longer than 200 characters (`attributes.url.full` of a record): the label
   shows its start and "…" and wraps; "Include" writes the whole value.
5. Filter `attributes.lab.case is json-body`, open a record: its body is a JSON text. Filter
   `attributes.lab.case is formula-values`: the record has values starting with `=`, `+`, `-` and `@`.
6. In the query bar, add `body matches (` (an invalid regular expression). The chip is red and says what is
   wrong in plain words, with the plugin's message behind the "i".
7. "Go to time" with an instant before the range: the range widens and the list opens there; one Back
   returns to the range and the place before.

## 12. Round 11: the leftovers

1. `BASE/?v=1&fake=live-slow&range=15m&main=services` (each answer takes 3 s), counters reset, acting on the
   tab for a minute: the counts move about every 18 s; no `stats` request is aborted and none is sent while
   one is in flight.
2. Press `?` on the default page: menus ("Choose in a menu…", "Close the menu") and dialogs ("Close the panel
   or dialog") are listed once each. Open a record's "Around this record" and press `?`: "In the lines
   around a record" lists its keys and Escape; no "In the list". Escape on the lines closes the view; `?`
   lists the list's keys again.
3. A download over three days of `fatal` records: the lines under the end start "Among the files the
   download has read: …". "New download" keeps the format chosen before.
