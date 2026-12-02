# Fields panel

The fields panel (design 3.4): pinned and opened fields, the fields of the loaded rows, all fields in the files of
the range, and the values of opened fields. Inventory U15 to U19. `BASE` is the development server of the walk;
`F` stands for `fakenow=1796020496789&range=1795761296-1796020497` (three days up to 2026-11-30 06:34:56 UTC);
`H` stands for `fakenow=1796020496789&range=1h`.

Read the browser console at every step: an error there fails the step.

## 1. The default panel

1. Open `BASE/?v=1&H` and wait for the list.
   - The panel shows three sections: "Pinned", "Fields of the N loaded rows" (N is the number of rows
     the list holds). Above them, under the filter, a switch "Loaded rows | All of the range" with "Loaded
     rows" pressed; "All of the range" shows "All fields in the files of the range" in place of the loaded
     rows' fields (Pinned stays). The choice is kept in this browser: a reload keeps it.
   - Pinned shows, in order: `level`, `service.name`, then `host.name`, `k8s.namespace.name`, `k8s.pod.name`,
     `k8s.container.name` (the fake has them). Each has its level mark (R, ·) and a share such as "100%".
   - Under `level` one line reads "derived: from the severity number, else the severity text".
   - None of the pinned fields is listed again in "Fields of the N loaded rows"; that section says "Pinned fields
     are listed above". In the loaded rows, `severity_text` and `severity_number` each have one line saying they
     are as sent and how `level` uses them.
   - Hovering a name shows its full path (`resource.attributes.service.name`).
   - "Fields of the N loaded rows" says "Share of the N loaded rows that carry each field; not the whole range"
     and lists fields with a share, most common first. At most 30 show, then "Show all M".
2. Open `BASE/__fake/counts?reset=1`, then `BASE/?v=1&H` again and wait.
   - `BASE/__fake/counts`: `fields.first` is 0 (nobody opened the query bar or "All fields"), and `stats` counts
     only the chart's requests: no field is open, so the panel asked nothing.
3. Scroll the list down so it loads more rows.
   - The heading's N grows; the panel does not flicker while scrolling between loads.

## 2. Opened fields

1. Click `level` in Pinned.
   - Its row shows ▾; under it: "In X of Y matching records (P%)" where Y is the chart's total exactly (compare
     with the chart's header). If Y differs from the chart's total, the sentence says why ("counted later than
     the chart, which shows T"): never two numbers side by side without a reason, values with counts and a bar each,
     `error`, `warn`, `info`… and "no severity" / "unknown severity" named as in the chart's legend; then
     "complete".
   - The address has `open=level`.
2. Open the value menu of `error` (click it, or focus it and press Enter).
   - It offers Include, Exclude, Only this, Copy value. Choose Include.
   - A chip `level is error` appears. The `level` block now reads "Counts ignore the filter on this field.";
     `error` has a ✓ in front (and "included" for a screen reader); `warn` and `info` keep their counts.
3. In the `error` menu choose Exclude.
   - The chip becomes "is not error"; the mark is ✕.
4. Open `BASE/?v=1&F&open=attributes.user.id` and wait until it reads complete or incomplete.
   - "In at least X of Y matching records (P%); for U of them it is not known." Y is the chart's total; X leaves
     out the U records whose values were never counted (seen before the fix: "In 59,268 of 94,438" with 36,171
     never counted).
   - "Not every value is listed: some parts of the range have more than 1,000 values, …" and "Incomplete: U of Y
     records could not be counted by value: the field has too many values in some files."
   - A "Filter the listed values" box narrows the values without any request; a "Search all its values" box
     asks `suggest`.
   - "Show more (N not shown)" adds 50 values each time.
   - File issues read "In the counted range: …", as in the chart.
5. Open `BASE/?v=1&F&open=attributes.session.bucket` and wait.
   - The same two sentences; it reads "incomplete", not "counting". The uncounted records are said once (in the
     note), not again as an issue.

## 3. A field that cannot be counted

1. Open `BASE/?v=1&F&open=attributes.request.id&w=in,resource.attributes.service.name,frontend` and wait.
   - "Cannot be counted: the M matching records hold at least N distinct values."
   - Over all services (without the condition) it is counted instead, mostly "no value" (the files without the
     key count as "no value", as on the plugin). The line begins with what is true and useful: "Too many
     different values to count. Search its values below, or see those of the loaded rows. At most U of the Y
     matching records have it." (U: every matching record of the files that could not count the field, with
     or without it; L3c checked this on `qd`.) The "Incomplete: …"
     note is not repeated under it.
   - A box "Search all its values". Type `a1` quickly: after a short pause one `suggest` request with `"term":"a1"`
     is sent (network panel), not one per key. The values that contain `a1` are listed; each has the value menu.
   - "Among the N loaded rows (not the whole range)" lists the field's values among the loaded rows with
     counts and shares, then "no value".
2. Type `zzzz`.
   - "no value contains “zzzz”", and one line on the files the search could not read ("Some values may be
     missing: …").
2b. Values longer than 256 bytes (`attributes.url.full`) show in this search as "…" with "start of longer
   values", and their menu offers only Copy; a full list says "more values match: type more". The default
   data has no uncountable field with such values: `Uncountable.test.tsx` covers it.
3. A field countable only in some files is `attributes.user.id` (2.4); the unit test `FieldsPanel.test.tsx`
   ("countable only in some parts") covers a part that cannot count it at all.

## 3b. Opened where it is, one scroll area, whole names

1. Open `BASE/?v=1&H`, scroll the panel down to a field near the end of "Fields of the N loaded rows" and click
   it.
   - Its values open right under it, where you clicked; nothing moves to the top; the panel does not jump.
2. Press "All of the range", scroll down to the Body group and open a field there.
   - Its values open under its row inside the long list; rows below it move down; scrolling on keeps every
     row in place.
3. Scroll with the mouse wheel over the panel from the top to the end of the list of all fields.
   - There is one scroll bar, the panel's. No list scrolls inside it.
4. Open `BASE/?v=1&H&open=attributes.nope`.
   - Under Pinned: "Opened, not in the lists below:" with `nope` and its state.
5. Widen the panel (when the frame lets it) and look at long names such as `k8s.container.name` and
   `app.config.k123`.
   - With room, names are whole. In a narrow panel a cut name ends with "…", and hovering it shows the whole
     path.
6. Open `BASE/?v=1&H&pin=level` and press "All of the range"; find `service.name` in Resource.
   - It reads "1 unnamed" (tooltip: "one service sends records without a service name") or "all", never
     "35/36".

## 4. One `stats` request for the chart and the opened fields

1. Open `BASE/__fake/counts?reset=1`, then `BASE/?v=1&F&open=level&open=resource.attributes.host.name` and wait
   until the chart and both fields are complete or incomplete.
   - `BASE/__fake/counts`: `stats.first` is 1.
2. Open a third field: click `service.name` in Pinned.
   - `stats.first` is 2: the field opened later asked alone (network: its body has only that key and no
     `timeline`). Its values open under its row in Pinned.
3. Close `level` (click it again).
   - No new request; its block goes away.

## 5. Slow: counting, stop and continue

1. Open `BASE/?v=1&F&fake=slow&open=level` (each part takes one second).
   - Under `level`: "counted the newest X of 3 days; about N s left" with Stop, and "(also stops the chart)".
     The chart shows the same words; the presence line says "records counted so far".
2. Click Stop.
   - The field reads "stopped: counted the newest X of 3 days; …" with Continue, word for word as the chart.
3. Click Continue. Counting goes on in both.

## 6. Failing and busy

1. Open `BASE/?v=1&F&fake=failing&fail=http500&open=level`.
   - The field reads "failed: …" with Retry; no counts of an earlier question are shown.
2. Open `BASE/?v=1&F&fake=failing&open=level` (only continuations fail).
   - The field shows the counts of the first part, then "failed: …" with Retry.
3. Open `BASE/?v=1&F&fake=busy&open=level`.
   - The field reads "waiting: the plugin is busy (attempt 1)", then counts (the chart's words).
4. Press "All of the range" in each of the three: the names part shows the same states in its own words
   ("listed the fields of the newest …", "failed: …", "waiting: …").

## 7. All fields in the files of the range

1. Open `BASE/__fake/counts?reset=1`, then `BASE/?v=1&F`, and press "All of the range" at the top of the panel.
   - One `fields` request (counts: `fields.first` 1; in development React may abort and resend the first).
   - "N fields in the files of 36 services; ordered by how many services carry them."
   - "2/36" beside a field: hovering it or Tab to it says which services carry it ("in 2 of 36 services:
     frontend, gateway"), counted when first hovered (one `stats` request with `<field> is not [no value]`).
   - A list that is cut ("Not every name is listed …") is not called "complete" beside it.
   - Groups "Resource", "Scope", "Attributes", "Body", "Record", each with its count; rows show
     "14/36" (a screen reader and the tooltip say "in 14 of 36 services").
2. Click "Resource" to fold it; click again to unfold.
3. Type `route` in "Filter fields by name".
   - All fields lists `http.route` (and any other name containing "route"); "M of N fields match"; no new
     `fields` request. The loaded rows' section is filtered the same way.
4. Open `BASE/?v=1&F&fake=wide` and press "All of the range".
   - Hundreds of `app.config.k…` and `feature.flag.f…` names; scrolling the list stays smooth and every row
     drawn is in place (the list is virtual).
5. Add a condition on the service (`service.name is one of` two services through the query bar).
   - A new `fields` request with that `where`; the summary adds "(only the files of service a, b)".
6. Keyboard: Tab into the list, then Arrow Down and Up, Home and End move between rows and scroll; Enter on a
   group folds it; Enter on a field opens it, with its values under its row in the list.

## 7b. More names than one answer lists, and long names

1. On an agent whose range holds more than 20,000 names (the day of `qd`), press "All of the range".
   - "Not every name is listed: some files hold more names than one answer gives (20,000). Type part of a
     name above to search them all."
2. Type part of a name that is not among those listed.
   - After a short pause one `fields` call with that `term` (limit 1,000) walks the range in parts; the line
     reads "Searching every name for “…”…", then "Every name was searched for “…”." and the name is listed.
   - The query bar's name completion does the same while it builds a condition.
3. With a filter typed, the pinned fields obey it: a pinned field whose name does not match is not listed, and
   "No pinned field matches “…”." says so when none does.
4. A name too long for its place (the fields panel, the chart's field picker, a chip, a column header, the
   builder's options) shows its tail after "…": whole segments when the last one fits
   (`…content.items[].text`), else the last segment cut at its front. The whole name shows on hover and in
   the opened field's menu.

## 8. Row actions

1. On `http.route` in the loaded rows' section, hover the row (or Tab to it) and press the ☆ button.
   - It becomes ★; the field moves to Pinned after the defaults and leaves the list below; the address `pin`
     lists the shown defaults and `attributes.http.route` (not the defaults the range lacks).
2. Its ⋯ menu: "Show as column" adds `cols=attributes.http.route` (the list's table shows it); "Copy name" copies
   the full path.
3. Press its + button ("Add a condition on http.route").
   - The query bar's builder opens for `http.route` at its operator step, with the focus in it.
4. Pin a field the range does not have, through the address: `BASE/?v=1&H&pin=level&pin=attributes.nope`.
   - Pinned shows `level`, and "Also pinned, not in this range: nope."

## 9. Live mode

1. Open `BASE/?v=1&fake=live&range=15m&open=level` (live).
   - Under Pinned: "Counts held while live; rows keep arriving." with "Refresh counts". The `level` block
     reads "In X of Y records that matched from 14:02:10 to 14:17:10": the window it counted. Its counts do
     not change while rows arrive and the chart's total grows.
2. Click "Refresh counts".
   - Only the opened fields are counted again, over the window live mode slid to: the window in the `level`
     block moves on and its counts change. The chart, the list and the range in the bar do not jump.

## 9b. A long count

1. Open `BASE/?v=1&fake=long&range=90d&paused=1&open=level`.
   - The field reads "In X of Y records counted so far" while the line under it grows part by part, word for
     word as the chart's line; after 20 s of work: "paused after 20 s of work on the agent; Continue counts the
     rest".

## 10. Narrow window

1. Open `BASE/checks/narrow.html?width=700&url=/?v=1%26H%26open=level` and click "Fields".
   - The drawer shows the panel without a horizontal scroll bar: names are cut with an ellipsis, the share and
     ⋯ stay visible, ☆ and + show when the row is hovered or holds the focus; the `level` values and their
     counts fit.
2. On a wide window, drag the panel's handle (or focus it: Home, End) to its narrowest and widest.
   - Nothing overflows. At the narrowest (200 px) a name such as `service.name` is whole: ☆ and + take no room
     until the row is hovered or a Tab reaches them (they stay in the Tab order, named "Pin …" and "Add a
     condition on …").

## 11. Second visit

1. On the default data (files that cannot be read in the range), open a field.
   - The chart's line says the file issues; the opened field does not repeat them. A field counted in a
     request of its own whose issues differ says its own.
