# Time

The time part of the bar (design 3.1): the range, the zone of display, "go to time" and refresh. Inventory
U01, U02 (the range part), U03. `BASE` is the development server of the walk; the links freeze the fake
plugin's clock at `fakenow=1796020496789` (2026-11-30 06:34:56.789 UTC).

## 1. Presets and the zone

1. Open `BASE/?v=1&fakenow=1796020496789`.
   - The bar starts with a button "Last 1 hour ▾". On a wide window, beside it: "2026-11-30 … to … UTC+hh:mm"
     (the local offset), then "Local | UTC" with "Local" pressed, "Go to time" and "Refresh".
   - The console has no errors.
2. Click "UTC".
   - "UTC" is pressed. The window text now ends in "UTC" and reads `2026-11-30 05:34:57 to 2026-11-30 06:34:57`.
   - The times in the list and in the chart change to UTC too (their features read `zone`).
   - The address has `zone=utc`. The browser's Back button does not undo the zone (it is not a history step):
     Back leaves the page or goes to the step before it was opened.
3. Open the range button again (click it, or Tab to it and press Enter).
   - A panel shows nine presets ("Last 5 minutes" to "Last 90 days"), with "Last 1 hour" pressed.
   - Tab moves through the presets and the inputs; Escape closes the panel and returns the focus to the button.
4. Click "Last 6 hours".
   - The panel closes; the button reads "Last 6 hours"; the address has `range=6h`.
   - The chart and the list ask again (their loading states show) and then show six hours.

## 2. Typed and absolute ranges

1. Open the range panel, type `3x` in "Last …", press Enter.
   - "Write a number and a unit: 90m, 3h, 2d." shows under the input; nothing else changes.
2. Type `90m`, press Enter.
   - The button reads "Last 90 minutes"; the address has `range=90m`.
3. With "UTC" pressed, open the panel again.
   - "From" and "To" are filled with the current window in UTC, with seconds; the label names "UTC".
4. Set From to `2026-11-29 22:00:00` and To to `2026-11-30 01:30:15`, press Enter in "To".
   - The button reads "2026-11-29 22:00:00 to 2026-11-30 01:30:15 UTC"; the address has
     `range=1795989600-1796002215` (in seconds; from to to, to not included).
   - "Refresh" is gone (the range is absolute).
5. Click "Local", then open the panel.
   - From and To show the same instants in the local zone, and the label and the button name the local
     offset.
6. Type an end before the start, press Apply.
   - "The end must be after the start." shows; the range does not change.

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
     (`range=216m`), and the address has `anchor=t:1796007600000000000`.
5. Choose an absolute range (2.4), then go to `2026-11-30 05:00:00` (after its end).
   - "… is after the end of the range."; widening keeps the start and moves the end to one minute after the
     instant.
6. With a relative range, go to `2026-12-01 00:00:00`.
   - "It is in the future; no range can hold it yet." and no button.
7. Type `yesterday`, press Enter.
   - "Write a time as YYYY-MM-DD HH:MM:SS." shows under the input.

## 5. Refresh

1. Open `BASE/?v=1` (no `fakenow`: the clock runs), wait a minute, click "Refresh".
   - The window text moves to the present second; the chart and the list ask again.
   - With `fakenow` set the window does not move (the clock is frozen) and nothing is asked: this is expected.

## 6. Narrow windows

1. Open `BASE/checks/narrow.html?width=700&url=%2F%3Fv%3D1%26fakenow%3D1796020496789`.
   - The bar is one line: the range button, "Local | UTC", "Go to time", "Refresh", then the frame's own
     buttons. The window text is hidden at this width (the button says the range).
   - The range panel and the go-to panel fit inside the frame (at most 90% of its width).
2. Choose an absolute range there.
   - The button shows it, cut with an ellipsis if it does not fit, and the zone stays visible beside it or
     in its accessible name; the bar wraps to at most two lines.
3. Open the same page with `width=400`.
   - The bar wraps to two lines; nothing runs off the right edge.
