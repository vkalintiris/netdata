# Query bar

The conditions, their builder and the free text (design 3.2). Inventory U05, U06, U08, U09 (U07, the value
menu, is a shared piece; its steps are in `foundation.md`, section 6). `BASE` is the development server of
the walk; `F` stands for `fakenow=1796020496789&range=1795761296-1796020497` (three days up to
2026-11-30 06:34:56 UTC).

Everything in sections 1 to 3 is done with the keyboard only: no mouse click after the first focus.

## 1. Building a condition

1. Open `BASE/?v=1&F`, click into "Add a condition" (or Tab to it).
   - A list opens under the input: "Reading the field names of the range…", then names grouped under
     "Resource attributes", "Scope", "Record attributes", "Body", "Record fields". Each shows its level mark,
     its short name and "in N of 36 services". Hovering a name shows its full path.
   - One `fields` request was sent (network panel: one call with `"op":"fields"`, no `term`). Typing more
     sends no other `fields` call.
2. Type `route`.
   - "http.route" (Record attributes) and the body's "request.path"-like names that contain "route" are
     listed; the first is highlighted. Arrow Down and Up move the highlight, wrapping at the ends.
3. Press Enter on "http.route".
   - A dashed draft shows "A http.route"; the list shows "is one of", "is not (or is missing)", "contains",
     "matches the regular expression".
4. Press Enter ("is one of").
   - The list shows values of `http.route` from `suggest` (`/pay`, `/cart`, …) and "no value" last. No option
     is highlighted.
   - The note under it says "Enter adds the condition with what is typed. To choose values, move with the
     arrows and press Enter."
5. Type `pa`.
   - After a short pause one `suggest` call with `"term":"pa"` is sent (not one per key), and the list shows
     "“pa”" first, then the values that contain "pa". Still nothing is highlighted.
6. Press Arrow Down twice, then Enter.
   - The second option is highlighted after the arrows; Enter puts it into the draft with a × beside it; the
     input is empty again.
7. Arrow Down to "no value", Enter; then Enter on the empty input.
   - A chip "A http.route is one of /pay…, no value" appears; the address has `w=in,attributes.http.route,…,!0`.
   - The chart and the list ask again. The bar itself sent nothing (network: no new call from it).
8. Press the browser's Back button.
   - The chip is gone and the list and chart show the previous question. Forward brings it back.

9. (Usability pass, item 5.) Type `service`, Enter, then at once, without pausing, `gateway` and Enter (with
   the browser tool's type action, which types fast).
   - The chip reads "service.name is gateway"; no keystroke is lost and no suggestion is taken instead.
10. Type `route`, Enter; click "is one of" with the mouse; type `abc` at once.
    - The input has the focus right after the click (the caret is in it) and shows `abc`. Enter adds
      "http.route is abc".
11. (Item 17.) Type `service.name` in the builder.
    - The option reads "35 named; 1 without a name" (the fake has one service without a name), not
      "in 35 of 36 services". Other fields read "in N of 36 services" or "in all 36 services".

## 2. Operators by kind, levels, numbers

1. Add `status_code` (Record attributes): the operators are "is one of", "is not (or is missing)", "is
   greater than", "is at least", "is less than", "is at most" (a number field has no "contains").
2. Choose "is at least", type `abc`, Enter.
   - "A number." shows; nothing is added. Type `500`, Enter: the chip reads "status_code is at least 500".
3. Add `level`, "is at least".
   - The values are the six levels; no request is sent for them. Choose "warn": the chip reads
     "level is at least warn".
4. Add `level`, "is one of": the values are the six levels, "unknown" and "no value".
5. Add `trace_id`: the only operator is "is one of" and no values are offered (type an id).

## 3. Editing and removing from the keyboard

1. With two chips, put the focus in the empty input and press Backspace.
   - The last chip leaves the row and becomes the draft, at its values (a single-value condition shows its
     value in the input).
2. Clear the input, press Backspace again.
   - A list operator's values leave one by one; then the operators are offered again; then the field name
     is back in the input.
3. Press Escape.
   - The draft is dropped and the chip is back unchanged. The address did not change.
4. Tab to a chip: Enter opens it for editing; Tab to its ×: Enter removes it (a history step).
5. Edit "level is one of error" to "level is one of error, fatal" and press Enter.
   - One chip, in the same place, with both values. Adding "level is one of" again from the empty input
     starts from "error, fatal" (one condition per key and family).
6. In the fields panel, use a field's "add a condition" (+) button on `host.name`.
   - The builder opens at the operators of `host.name`, with the focus in its input.
7. Open `host.name`'s values in the fields panel, then add a condition on `host.name` with "is one of".
   - The values offered are the panel's, with their counts, and the note says "Values with their counts,
     from the fields panel, where this field is open." No `suggest` call is sent.

## 4. Free text

1. Open `BASE/?v=1&F`. Under the free text box one short line reads "Searches the body for text, ignoring
   case: slower over long ranges." Hovering it shows the rest (names are not searched; JSON bodies).
   (Item 17: the paragraph is gone; it moves behind the shared info mark when the page has one.)
   - "Search" and "Clear" are there, disabled; they stay in place as text is typed, so nothing moves.
2. (Item: switches with no text.) With the box empty, press "All fields", then "Whole value".
   - Both show as pressed; the address does not change and the browser's Back button has no new step.
3. Type `timeout` (the line now names “timeout”), press Enter.
   - The address has `q=timeout&qs=all&qm=equals` in one history step; the chart and the list ask again.
4. Press "Contains".
   - Now a history step (the question changed); the line reads "Searches every field for “timeout”, ignoring
     case: slower over long ranges."
5. Type something else and press Escape.
   - The box returns to `timeout`; nothing is asked.

## 5. Marks from the answers

The list and the statistics publish what their answers say into the shared `state/outcome.ts`.

1. Open `BASE/?v=1&F&w=regex,attributes.user.id,u.*&q=pay`.
   - The chip carries "searched" (the fake searches `user.id` by reading rows); its tooltip says "searched:
     slower over long ranges". The free text box shows "searched" too.
2. Open `BASE/?v=1&F&fake=failing&fail=bad_request&w=in,level,error`.
   - The chip has a red border and reads "simulated refusal of the first condition" beside it. The colour is
     not the only sign: the message is text.
3. Edit that chip (any change).
   - The refusal mark goes at once (it belonged to the old query).

## 6. Narrow windows

1. Open `BASE/checks/narrow.html?width=700&url=%2F%3Fv%3D1%26fakenow%3D1796020496789%26w%3Din%2Clevel%2Cerror`.
   - Chips and the input wrap; the completion list fits the frame (at most 92% of its width).
   - The free text box, its two switches and "Clear" wrap without running off the right edge.
   - (Item 21.) The query bar takes at most three lines at this width with one chip: chips and input, the
     text box with its buttons, and the one-line description.
