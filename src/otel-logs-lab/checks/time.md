# Time

The time part of the bar (design 3.1): the range, the zone of display, "go to time" and refresh. Inventory
U01, U02 (the range part), U03. `BASE` is the development server of the walk; the links freeze the fake
plugin's clock at `fakenow=1796020496789` (2026-11-30 06:34:56.789 UTC).

## 1. Presets and the zone

1. Open `BASE/?v=1&fakenow=1796020496789`.
   - On a window 1280 px wide or more, the bar starts with the presets `5m 15m 1h 2h 6h 24h 7d 30d 90d`
     (`1h` pressed; hovering one says "Last 5 minutes" and so on). Then a box "Last 1 hour 2026-11-30 … to
     … UTC+hh:mm ▾" (the local offset), then "Local | UTC" with "Local" pressed, "Go to time" and "Refresh".
   - Narrower than 1280 px the presets are not in the bar; the range box opens them.
   - The console has no errors.
2. Click "UTC".
   - "UTC" is pressed. The window text in the range box reads `2026-11-30 05:34:57 to 06:34:57 UTC`.
   - The times in the list and in the chart change to UTC too (their features read `zone`).
   - The address has `zone=utc`. The browser's Back button does not undo the zone (it is not a history step):
     Back leaves the page or goes to the step before it was opened.
3. Open the range button again (click it, or Tab to it and press Enter).
   - A panel shows nine presets ("Last 5 minutes" to "Last 90 days"), with "Last 1 hour" pressed.
   - Tab moves through the presets and the inputs; Escape closes the panel and returns the focus to the button.
4. Click "Last 6 hours".
   - The panel closes; the button reads "Last 6 hours"; the address has `range=6h`.
   - The chart and the list ask again (their loading states show) and then show six hours.
5. Click `24h` among the presets in the bar (wide window).
   - One click: the range is "Last 24 hours", a history step.
6. (Usability pass, item 6.) Note the left edge of "Local | UTC". Switch between `1h`, an absolute range
   (section 2) and `7d`, and between Local and UTC.
   - "Local | UTC", "Go to time" and "Refresh" do not move: the range box keeps its width, and a long range
     is cut with an ellipsis; hovering the box shows the whole range. Nothing below the bar moves.

## 2. Typed and absolute ranges

1. Open the range panel, type `3x` in "Last …", press Enter.
   - "Write a number and a unit: 90m, 3h, 2d, or 45 minutes." shows under the input; nothing else changes.
   - The same refusal for `1.5h`, `0m` and `minutes`. The box takes words too: `last 45 minutes`, `45 min`,
     `2 weeks` (read as "Last 14 days"), `30 sec`.
2. Type `90m`, press Enter.
   - The button reads "Last 90 minutes"; the address has `range=90m`.
3. With "UTC" pressed, open the panel again.
   - "From" and "To" are filled with the current window in UTC, with seconds; the label names "UTC".
4. Set From to `2026-11-29 22:00:00` and To to `2026-11-30 01:30:15`, press Enter in "To".
   - The button reads "2026-11-29 22:00:00 to 2026-11-30 01:30:15 UTC" (the whole range on hover only when the
     box cuts it); the address has
     `range=1795989600-1796002215` (in seconds; from to to, to not included).
   - "Refresh" stays in place but is disabled; hovering it says "An absolute range does not move".
5. Click "Local", then open the panel.
   - From and To show the same instants in the local zone, and the label and the button name the local
     offset.
6. Type an end before the start, press Apply.
   - "The end must be after the start." shows; the range does not change.
   - A From with a fraction (`…22:00:00.5`) gives "A range is in whole seconds."; `2026-02-30 …` gives "From: No
     such date."

7. (Item 8.) Open `BASE/?v=1&fakenow=1796020496789&range=1774692000-1774864800` with "Local" pressed, on a
   machine whose zone has daylight saving (the walk's machine: Europe/Athens).
   - The range reads `2026-03-28 12:00:00 UTC+02:00 to 2026-03-30 13:00:00 UTC+03:00`: each end with its own
     offset. In the range panel, From shows `UTC+02:00` beside it and To `UTC+03:00`.
   - With "UTC" pressed it reads `2026-03-28 10:00:00 to 2026-03-30 10:00:00 UTC`.

## 3. History

1. Open `BASE/?v=1&fakenow=1796020496789`, choose "Last 24 hours", then "Last 7 days".
2. Press the browser's Back button.
   - The button reads "Last 24 hours"; the chart and the list ask for 24 hours again.
3. Press Back again.
   - "Last 1 hour". Forward returns to "Last 24 hours".

## 4. Go to time

1. Open `BASE/?v=1&fakenow=1796020496789&zone=utc`, click "Go to time".
   - A panel with one input and the label "Open the list at (YYYY-MM-DD HH:MM:SS, UTC)".
2. Type `2026-11-30 06:00:00.5`, press Enter.
   - The panel closes. The address has `anchor=t:1796018400500000000`. The list opens at that instant
     (when the list feature reads `anchor`).
3. Open it again, type `2026-11-30 03:00:00`, press Enter.
   - "2026-11-30 03:00:00 UTC is before the start of the range." and a button "Widen the range to include it".
   - The range does not change until the button is pressed.
4. Press the button.
   - The button reads "Last 216 minutes": a relative range that reaches about one minute before the instant
     (`range=216m`), and the address has `anchor=t:1796007600000000000`. It is one history step: Back returns
     to "Last 1 hour".
5. Choose an absolute range (2.4), then go to `2026-11-30 05:00:00` (after its end).
   - "… is after the end of the range."; widening keeps the start and moves the end to one minute after the
     instant.
5b. Open "Go to time" again.
   - The box holds the time the list stands at (the address's anchor), in the zone of display; with no
     anchor, the last time typed in this tab.
6. With a relative range, go to `2026-12-01 00:00:00`.
   - "It is in the future; no range can hold it yet." and no button.
7. Type `yesterday`, press Enter.
   - "Write a time as YYYY-MM-DD HH:MM:SS." shows under the input.

## 5. Refresh

1. Open `BASE/?v=1&paused=1` (no `fakenow`: the clock runs; paused, so live mode does not move the window
   itself), wait a minute, click "Refresh".
   - The window text moves to the present second; the chart and the list ask again.
   - With `fakenow` set the window does not move (the clock is frozen) and nothing is asked: this is expected.

## 6. Narrow windows

1. Open `BASE/checks/narrow.html?width=700&url=%2F%3Fv%3D1%26fakenow%3D1796020496789`.
   - (Item 21.) The time part is one line and all of it is in view: the range box with the range's name only
     ("Last 1 hour"; the window on hover), "Local | UTC", "Go to" and "↻" (Refresh; both named in full for
     screen readers and on hover). The presets are behind the range box.
   - The range panel and the go-to panel fit inside the frame (at most 90% of its width).
2. Choose an absolute range there.
   - The box shows it cut with an ellipsis; hovering it shows the whole range with its zone; the box keeps
     its width.
3. Open the same page with `width=400`.
   - The bar stays one row of the same height; what does not fit is cut at the end of its area, never pushed
     to a second row.

## 7. Second visit

1. With `range=1h&zone=utc`, "Go to time" an instant half an hour before the start; choose "Widen the range
   to include it".
   - One history step: the range widens (`range=150m`) and the list opens at the instant; one Back returns
     to `range=1h` with no anchor.
2. Make the range box cut its label (a narrow window or a long absolute range) and hover it.
   - The whole range shows in a tooltip; Tab stops on the button only, never on the label inside it.
