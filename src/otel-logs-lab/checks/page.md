# Page

The page's own features (design 3.7, 3.9, 3.10): copy link, saved searches, the history steps, the
connection's message, the explanation of empty answers, the keyboard and its sheet, the density of the list,
narrow windows and themes. The conventions are in `README.md` (`BASE`, `fakenow`, the own server and tab).

`A` below is `BASE/?v=1&fakenow=1796020496789&zone=utc`. With `range=15m` that page asks the window
`1796019597-1796020497`.

Read the console at every step: an error there fails the step.

## 1. Copy link

1. Open `A&range=15m&w=in,resource.attributes.service.name,checkout&q=timeout`. Note the first five rows.
   - The bar ends with "Copy link", "▾", "Saved", "Compact" and "?".
2. Click "Copy link".
   - "Link copied: the range is fixed and the list starts where it is." shows next to it and fades after a
     few seconds.
   - Read the clipboard (in the page's console: `await navigator.clipboard.readText()`). The link holds
     `range=1796019597-1796020497`, the condition, `q=timeout`, `fake`/`fakenow` as they were, and `v=1`.
3. Scroll the list down a few screens and wait one second (the list writes `anchor`). Click "Copy link"
   again; open the copied link in a new tab.
   - The new tab shows the same range, the same chip and text, and the list starts at the row that was at
     the top of the first tab. The chart's total is the same in both tabs.
4. In the first tab, open "▾", choose "Copy link with a live range".
   - The link holds `range=15m` and no `anchor`. Opened in a new tab, the list starts at the newest end.
5. Choose an absolute range with the time feature, then open "▾".
   - "Copy link with a live range (the range is fixed)" is shown disabled.
6. Press `y` (the focus on the page, not in a box).
   - The confirmation shows again; the clipboard holds the exact link.
7. Block the clipboard (in Chrome: site settings, Clipboard: block) and click "Copy link".
   - "Copy it by hand:" with the link in a selected box, and "Close". Restore the setting afterwards.

## 2. Links that are newer or broken

1. Open `BASE/?v=9&fakenow=1796020496789&range=15m`.
   - The frame's notice says the link was made by a newer page (version 9); the page works.
2. Open `A&range=15m&w=zz,x&order=sideways&anchor=t:abc`.
   - The notice names `w` and `order`; the list's own note covers the anchor; chart and list answer.
3. Open `A&range=15m&rec=no-such-record`.
   - The record panel says the record no longer exists; the page works.

## 3. Saved searches

1. Open `A&range=6h&w=gte,level,warn&q=timeout`. Press `s`.
   - The popover "Saved searches" opens with the focus in the name box, filled with
     `level gte warn, "timeout"`. "Keep the range" is not checked and names the range ("the last 6h").
2. Type `Warnings with timeout` and press Enter.
   - "Saved “Warnings with timeout”." and the list holds it with "any range". The button reads "Saved (1)".
3. Reload the page and press `s`.
   - The search is still listed.
4. Close the popover (Escape). Remove the chips and the text; choose "Last 24 hours". Press `s`, Tab to the
   saved search, press Enter.
   - The popover closes; the chips and the text are back; the range stays "Last 24 hours".
   - Back (browser) once: the page without chips returns. Forward: the saved search again.
5. Save the current search again with "Keep the range" checked, under the name `With range`. Choose
   "Last 1 hour", then open `With range`.
   - The range returns to "Last 24 hours".
6. In the list, with the focus on a saved search: ↓ and ↑ move between searches; F2 opens a name box
   (Escape leaves it without closing the popover; Enter renames); typing the other search's name and Enter
   says "Another saved search has that name."; Delete removes the search and shows "Deleted … Undo"; Undo
   brings it back.
7. Typing an existing name in the save box turns "Save" into "Replace" with a line naming it.
8. In the console: `localStorage.setItem('otel-logs-lab.saved-searches', '{"v":2,"items":[]}')`; reload,
   press `s`.
   - "…written by a newer page. They are left as they are; new ones last for this visit only." Saving still
     works for the visit; after a reload the stored text is unchanged
     (`localStorage.getItem('otel-logs-lab.saved-searches')`). Remove the key afterwards.

## 4. History: only questions add steps

Note `history.length` in the console before each part.

1. Open `A&range=6h`. Change the range to "Last 24 hours", add a condition from a value's menu (Include),
   type `timeout` in the free text and press Enter.
   - `history.length` grew by three. Back three times walks back text, condition and range, one each; the
     page asks again each time. Forward three times returns.
2. Now open and close a field, pin one, show a value as a column, switch Lines/Table, Newest/Oldest, open a
   record and close it, switch Logs/Services and back, click "Compact" twice, open and close "Saved" and
   the "?" sheet, scroll the list.
   - `history.length` did not grow.
3. With `range=15m`, change the range to `1h`, then Back.
   - The window text shows a window that ends now again (with `fakenow`, the same frozen instant); the chart
     counts anew.

## 5. The connection

For each `X` below open `A&range=6h&fake=failing&fail=X`.

| `X` | What must show |
|---|---|
| `unreachable` | One red line at the top: "The agent cannot be reached." with "Since hh:mm:ss (N calls)." |
| `unauthorized` | "The agent refused the token (HTTP 401)." (a fake sends no token header: "refused the token") |
| `forbidden` | "The agent refused the token (HTTP 403)." |
| `timeout` | "The agent timed out waiting for the plugin (HTTP 504)." |
| `not_json` | "The agent answered with something that is not JSON." |
| `http500`, `bad_request` | No red line: the agent answered. The parts show their own failure (and the refusal at the chip). |

1. For each kind: there is exactly one red line for the page, whatever the number of parts that failed;
   the call count grows while the parts retry by themselves, then stops.
2. Click "Retry everything".
   - With `fakenow` set, resolving `6h` again gives the same window, so the page reloads; the line comes
     back with a count from one. (Without `fakenow`, a relative range is resolved anew and every part asks
     again without a reload.)
3. In the development panel switch the scenario to `default`.
   - The red line goes away as soon as answers arrive; the parts answer.
4. Open `A&range=6h&fake=failing` (continuations fail) and `A&range=6h&fake=busy`.
   - No red line in either: the chart's continuation failure is the chart's, busy is shown per part.
5. Drift cannot be made with the fake: it is covered by the unit tests (`connection.test.ts`).

## 6. Empty answers

1. Open `A&range=6h&w=gte,level,warn&w=in,resource.attributes.service.name,no-such-service`.
   - Once the chart has counted, a line under the bar reads "The conditions matched nothing in this range.
     The range holds logs." with "Remove the last condition (service.name is one of no-such-service)" and
     "Widen the range to 24h". The list and the chart show their own "nothing" in their places.
2. Click "Remove the last condition".
   - The service chip is gone (one history step), the line disappears, rows show.
3. Open `A&range=6h&q=zzzzzz`.
   - The same line with "Clear the free text"; clicking it clears the box.
4. Open `A&range=1700000000-1700086400`.
   - "There are no logs in this range. This node has received logs at other times." with "Widen the range to
     7d".
5. "This node has not received OpenTelemetry logs" (with the exporter settings) cannot be made with the
   fake, which always has data: it is covered by `PageBar.test.tsx`. Against an agent with no logs it shows
   on an unfiltered page.
6. Open `A&range=6h` and use the page: no line about empty answers appears at any time.

## 7. The keyboard

Click an empty part of the page first, so that no box has the focus.

1. Press `?`.
   - "Keyboard shortcuts" opens: "Anywhere (not while typing)" with `?`, `/`, `b`, `q`, `c`, `f`, `l`, `r`,
     `v`, `s`, `y` and live mode's `p`; then the keys of the list, the record, the fields, the query bar, the free-text box, the
     chart's field picker, the saved searches, menus and dialogs. No "Keys used twice" line.
   - `?` again, or Escape, closes it.
2. Press `l`: the list has the focus (its outline); ↓ moves the cursor. `c`: the chart's first control.
   `f`: the fields panel's first control. `q`: the query bar. `b`: the range button.
3. Press `r` with no record open: a screen reader hears "No record is open." (the live region; nothing
   visible changes). Open a record, press `l` then `r`: the record panel has the focus; ↓ moves to the
   next record.
4. Press `/`: the free-text box has the focus with its text selected. Type `lb/qv`: the letters go into the
   box; nothing else happens.
5. Press `v`: the services view shows; `v` again: the logs.
6. Press `s`: the saved searches open. Press `y`: the link is copied.
7. Open a value's menu (right-click a value in the list) and press `l`: the menu's own jump to an item
   happens, the focus does not leave the menu.

## 8. Narrow windows, density, themes

1. Open `BASE/checks/narrow.html?width=700&height=900&url=/%3Fv%3D1%26fakenow%3D1796020496789%26range%3D6h`.
   - The page's controls wrap with the bar and stay usable. Lines about the connection or an empty answer
     take the whole width.
   - Click inside the frame, press `f`: the fields drawer opens; `f` again closes it. `?` shows the sheet
     within the width.
2. Click "Compact".
   - It shows pressed. Reload: still pressed (`localStorage.getItem('otel-logs-lab.density')` is
     `compact`, and `<html data-density="compact">`). The list's rows change only once the list reads the
     density (see the page's report).
3. Switch to dark colours (the frame's button) and repeat steps 5.1 and 6.1.
   - The red line and the empty line read well in dark colours.
