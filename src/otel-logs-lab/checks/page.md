# Page

The page's own features (design 3.7, 3.9, 3.10): copy link, saved searches, the history steps, the
connection's line, the explanation of empty answers, the keyboard and its sheet, the density of the list,
narrow windows and colours. The conventions are in `README.md` (`BASE`, `fakenow`, the own server and tab).

`A` below is `BASE/?v=1&fakenow=1796020496789&zone=utc`. With `range=15m` that page asks the window
`1796019597-1796020497`.

Where the page's pieces are:
- In the bar's tools area (on the right, before "Logs | Services"): "Copy link" with "▾", "Saved", "Compact"
  and "?". On a narrow window they are in the "⋯" menu.
- Under the query bar (the notice area): the connection's line and the explanation of an empty answer.
  Nothing is there when all is well.
- Confirmations ("Link copied") are toasts near the bottom of the page; nothing in the bar moves.

Read the console at every step: an error there fails the step.

## 1. Copy link

1. Open `A&range=15m&w=in,resource.attributes.service.name,checkout&q=timeout`. Note the first five rows.
   - The bar is one row; "Copy link ▾", "Saved", "Compact" and "?" are whole, not cut.
2. Click "Copy link".
   - A toast "Link copied: it opens this range and this place in the list." shows and fades; the bar does
     not move.
   - Read the clipboard (in the page's console: `await navigator.clipboard.readText()`). The link holds
     `range=1796019597-1796020497`, the condition, `q=timeout`, `fake`/`fakenow` as they were, and `v=1`.
3. Scroll the list down a few screens and wait one second (the list writes `anchor`). Click "Copy link"
   again; open the copied link in a new tab.
   - The new tab shows the same range, the same chip and text, and the list starts at the row that was at
     the top of the first tab. The chart's total is the same in both tabs.
   - No line shows under the query bar in the new tab, at any time (finding 9 of usability pass 1).
4. In the first tab, open "▾", choose "Copy link that follows the present (live range)".
   - The link holds `range=15m` and no `anchor`. Opened in a new tab, the list starts at the newest end.
5. Choose an absolute range with the time feature, then open "▾".
   - "Copy link with a live range (the range is fixed)" is shown disabled.
6. Press `y` (the focus on the page, not in a box).
   - The toast shows again; the clipboard holds the exact link.

## 2. Links that are newer or broken

1. Open `BASE/?v=9&fakenow=1796020496789&range=15m`.
   - The frame's notice says the link was made by a newer page (version 9); the page works.
2. Open `A&range=15m&w=zz,x&order=sideways`.
   - The notice names `w` and `order`; chart and list answer. The notice stays until "Dismiss".
3. Open `A&range=15m&rec=no-such-record`.
   - The record panel says "This link does not name a record: its record id is not one the agent can read.
     Check that the whole link was copied." with no Retry (the agent refuses an id that is not one); the
     page works.

## 3. Saved searches

1. Open `A&range=6h&w=gte,level,warn&w=in,resource.attributes.service.name,frontend&q=timeout`. Press `s`.
   - The dialog "Saved searches" opens with the focus in the name box, filled with
     `level is at least warn, service.name is frontend, "timeout"`. "Keep the range" is not checked and
     names the range ("the last 6h").
2. Type `Warnings with timeout` and press Enter.
   - "Saved “Warnings with timeout”." and the list holds it with "any range". The tools read "Saved (1)".
3. Reload the page and press `s`.
   - The search is still listed.
4. Close the dialog (Escape). Remove the chips and the text; choose "Last 24 hours". Press `s`, Tab to the
   saved search, press Enter.
   - The dialog closes; a toast says it opened; the chips and the text are back; the range stays "Last 24
     hours".
   - Back (browser) once: the page without chips returns. Forward: the saved search again.
5. Save the current search again with "Keep the range" checked, under the name `With range`. Choose
   "Last 1 hour", then open `With range`.
   - The range returns to "Last 24 hours".
6. In the list, with the focus on a saved search: ↓ and ↑ move between searches; F2 opens a name box
   (Escape leaves it and the dialog stays open; Enter renames); typing the other search's name and Enter
   says "Another saved search has that name."; Delete removes the search and shows "Deleted … Undo"; Undo
   brings it back.
7. Typing an existing name in the save box turns "Save" into "Replace" with a line naming it.
8. In the console: `localStorage.setItem('otel-logs-lab.saved-searches', '{"v":2,"items":[]}')`; reload,
   press `s`.
   - "…written by a newer page. They are left as they are; new ones last for this visit only." Saving still
     works for the visit; after a reload the stored text is unchanged. Remove the key afterwards.

## 4. History: questions, and opening a record or a view, add steps

Note `history.length` in the console before each part.

1. Open `A&range=6h`. Change the range to "Last 24 hours", add a condition from a value's menu (Include),
   type `timeout` in the free text and press Enter.
   - `history.length` grew by three. Back three times walks back text, condition and range, one each; the
     page asks again each time. Forward three times returns.
2. Click a row (the record opens), press ↓ in the record twice (other records), then Back.
   - Opening added one step; moving replaced it; Back closes the record and keeps the question.
3. Open a record and close it with its "Close".
   - `history.length` is as before the opening (closing went back).
4. Open and close a field, pin one, show a value as a column, switch Lines/Table, Newest/Oldest, switch
   Logs/Services and back, click "Compact" twice, open and close "Saved" and the "?" sheet, scroll the list.
   - `history.length` did not grow.
5. With `range=15m`, change the range to `1h`, then Back.
   - The window ends now again (with `fakenow`, the same frozen instant); the chart counts anew.

## 5. The connection

For each `X` open `A&range=6h&fake=failing&fail=X`.

| `X` | What must show under the query bar |
|---|---|
| `unreachable` | One red line: "The agent cannot be reached." with "Since <date> hh:mm:ss UTC, N requests." |
| `unauthorized` | "The agent did not accept the token of this page." and "A token lasts a few hours: …", without "Each part tries again by itself" |
| `no_token` | "The agent asks for a token, and this page has none." |
| `forbidden` | "The agent did not accept the token of this page." |
| `timeout` | "The agent timed out waiting for the plugin." (the status, 504, behind the "i" mark) |
| `not_json` | "The agent answered with something that is not JSON." |
| `http500`, `handler`, `bad_request` | No line: the agent answered. The parts show their own failure (the refusal at the chip). |

1. For each kind there is exactly one line for the page, whatever the number of parts that failed; the count
   grows while the parts retry by themselves, then stops.
2. Click "Retry everything".
   - The line goes at once; the parts ask again; when they fail again, the line comes back.
3. In the development panel switch the scenario to `default`.
   - The line goes away as soon as answers arrive, and does not come back.
4. `A&range=6h&fake=failing&fail=not_json`, then the panel to `default`, then a reload of the page, then a
   copied link opened in a new tab: no line in either (finding 9).
5. `A&range=6h&fake=failing` (continuations fail) and `A&range=6h&fake=busy`: no line; the parts say it.
6. `A&range=6h&fake=drift`: one amber line (not red) "Some answers are not in the form this page expects.",
   whatever the number of operations, with an "i" that lists the differences; the page still shows rows and
   counts.
7. `A&range=6h`: no line, at any time, while you use the page.

## 6. Empty answers

1. Open `A&range=6h&w=gte,level,warn&w=in,attributes.http.route,/no-such-route`.
   - Once the chart has counted, under the query bar: "Nothing matches these conditions in this range. The
     range holds other logs." with "Remove “http.route is /no-such-route”" and "Widen the range to 24h".
     The list and the chart show their own "nothing" in their places.
2. Click the remove button.
   - The route chip is gone (one history step), the line disappears, rows show.
2b. Open `A&range=6h&w=gte,level,warn&w=in,resource.attributes.service.name,no-such-service`.
   - "The services in the conditions have no logs in this range." with "Remove “service.name is
     no-such-service”" and "Go to the newest logs (…)": nothing is said of the other services (L3c).
2c. Open `A&range=6h&w=gt,attributes.http.route,5`.
   - The "Nothing matches" line adds "A comparison matches only records whose value is a number."
3. Open `A&range=6h&q=zzzzzz`.
   - The same line with "Clear the search text"; clicking it clears the box.
4. Open `A&range=1700000000-1700086400`.
   - "No logs arrived in this range. This node has logs from other times." with "Go to the newest logs
     (<date and time of the newest record>)" and "Widen the range to 7d" (the newest record lies after this
     range, so older records may lie before it).
   - One `rows` call of limit 1 over all time (`after` 1), newest first, asks for the newest record.
4b. Open `BASE/?v=1&fake=old&range=1h` (no `fakenow`: the fake's data ends five weeks before now).
   - "No logs arrived in this range. This node has logs from other times." with "Go to the newest logs (…)"
     and no "Widen the range": a wider range ending now cannot reach records five weeks old. With
     `range=90d` there is no empty line (the range holds the records).
   - Click "Go to the newest logs": the range is the hour ending at the first whole minute after the newest
     record, as one history step; the list shows that record at its top. Back returns to the empty hour.
5. Open `A&fake=empty`.
   - "This node has not received any OpenTelemetry logs yet." with the three environment variables, and an
     "i" that explains the Collector and the listener.
6. Open `A&range=6h` and use the page: no line about empty answers appears at any time.

## 7. The keyboard

Click an empty part of the page first, so that no box has the focus.

1. Press `?`.
   - "Keyboard shortcuts" opens: "Anywhere (not while typing)" with `?`, `/`, `b`, `q`, `c`, `f`, `l`, `r`,
     `v`, `s`, `y` (and live mode's `p` once live registers it); then the keys of the list, the record, the
     fields, the query bar, the free-text box, the chart's field picker, the saved searches, menus ("Choose
     in a menu…", "Close the menu") and dialogs ("Close the panel or dialog"), each line once. No "Keys used
     twice" line.
   - `?` again, or Escape, closes it.
2. Press `l`: the list's rows have the focus; ↓ moves the cursor. `c`, `f`, `b`: the chart, the fields
   and the bar take the focus (an outline or the next Tab lands inside). `q`: the cursor is in the query
   bar's condition box; type `lb`: the letters go into the box, nothing else happens.
3. Press `r` with no record open: nothing visible changes (a screen reader hears "No record is open.").
   Open a record, press `l` then `r`: the record has the focus; ↓ moves to the next record.
4. Press `/`: the free-text box has the focus with its text selected. Type `lb/qv`: the letters go into the
   box; nothing else happens.
5. Press `v`: the services view shows; `v` again: the logs.
6. Press `s`: the saved searches open. Escape, then `y`: the link is copied.
7. Open a value's menu (right-click a value in the list) and press `l`: the menu's own jump happens, the
   focus does not leave the menu.

## 8. Narrow windows, density, colours

1. Open `BASE/checks/narrow.html?width=700&height=900&url=/%3Fv%3D1%26fakenow%3D1796020496789%26range%3D6h`.
   - The bar is one row; the page's tools are in "⋯". From "⋯": "Saved" opens its dialog, "?" the sheet.
   - Click inside the frame, press `f`: the fields drawer opens with the focus in its filter box (so a
     second `f` types there); Escape closes it. `s` and `?` work although the "⋯" menu is closed.
   - Inside the frame, open `…%26w%3Din,resource.attributes.service.name,nope` (as in 6.1): the line is
     whole, wraps within the width, and its buttons are reachable.
2. Click "Compact" (wide window).
   - It shows "✓ Compact", filled. Reload: still on (`localStorage.getItem('otel-logs-lab.density')` is
     `compact`, and `<html data-density="compact">`). The list's rows are tighter once the list reads it.
3. Switch the colours to dark (the frame's icon button) and repeat 5 (`unreachable`), 5.6 and 6.1.
   - The lines read well in dark colours.

## 9. Second visit

1. On 3 days with `w=in,attributes.http.route,/nothing-here`.
   - "Nothing matches these conditions in this range. … In the counted range: 5 files could not be read
     (simulated corruption); 11 files only in remote storage could not be fetched. This speaks only of the
     files that could be read." The reasons are the count's own.
2. Press `?`.
   - Every group comes from the features that are on the page (list, record, fields, query bar, free text,
     chart, saved searches, menus, dialogs); keys read as people read them (↑ ↓, Page Up); no group is
     listed twice; no "Keys used twice" line.

## Usability pass 2

1. "Copy link": the button reads "Copied ✓" for two seconds in the same width, and a toast says what was
   copied. A refused (or unanswered) clipboard opens the dialog with the link.
2. The colours button carries the word "Colours" beside its sign on wide windows (the sign alone when
   narrow). A change of colours reaches the page's other open tabs.
3. Against an agent there is no development panel at the bottom; against the fake plugin its switches show.
