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
   - "http.route" (Record attributes) and any other name that contains "route" are listed; the first is
     highlighted. Arrow Down and Up move the highlight, wrapping at the ends.
3. Press Enter on "http.route".
   - A dashed draft shows "A http.route"; the list shows "is one of", "is not (or is missing)", "contains",
     "matches the regular expression".
4. Press Enter: the first operator ("is one of") is highlighted, and Enter takes it.
   - The list shows values of `http.route` from `suggest` (`/pay`, `/cart`, …) and "no value" last. No option
     is highlighted until something is typed.
   - The note under it says "Enter adds the condition with what is typed. To choose values, move with the
     arrows and press Enter."
   - While parts arrive (about two seconds over three days) the note says "Still searching older files
     (complete from <time> <zone>)", the time moving back; then it goes. Files the search could not read are
     said in one line: "Some values may be missing: N files in remote storage were not searched; M files could
     not be read." Nothing is said about parts stopped by their time limit.
5. Type `pa`.
   - After a short pause one `suggest` call with `"term":"pa"` is sent (not one per key), and the list shows
     "“pa”" first, then the values that contain "pa". The first option ("“pa”", what was typed) is
     highlighted; a value equal to the typed text stands first instead.
6. Press Arrow Down once, then Enter.
   - The second option is highlighted after the arrow; Enter puts it into the draft with a × beside it; the
     input is empty again.
6b. At the start of a new condition (empty input, no draft) nothing is highlighted: a second Enter right
   after a condition was added does nothing.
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
2. Choose "is at least": the note reads "Compared as numbers: type a number. Records whose value is not a
   number never match." Type `abc`, Enter.
   - "Type a number: a comparison needs one (such as 42 or 1.5)." shows; nothing is added (also for ` 12`
     and `0x10`, which the plugin refuses). Type `500`, Enter: the chip reads "status_code is at least 500".
2b. Add `http.route` (a text field): the operators are all eight, comparisons included.
3. Add `level`, "is at least".
   - The values are the six levels; no request is sent for them. Choose "warn": the chip reads
     "level is at least warn".
4. Add `level`, "is one of": the values are the six levels, "unknown" and "no value".
5. Add `trace_id`: the only operator is "is one of" and no values are offered; the note says "Values of this
   field are not offered: paste or type the whole value." Paste an id and press Enter: the chip reads
   "trace_id is <id>" and no `suggest` call is sent.
6. Add `severity_number`: its operators follow the kinds the `fields` answer reports for it (the fake reports
   numbers, so "is greater than" … are offered); no table of names decides it.

## 2b. Long, non-ASCII and many values

1. Add `url.full`, "is one of" (wait for the parts).
   - Values longer than 256 bytes are not offered (no record has their first 256 bytes as its value); the
     note says "Some values are longer than can be shown; to find them, use “contains”." and "More values
     match: type more."
2. Escape, add `url.full`, "contains".
   - The long ones are offered, cut with "…" and "start of longer values: as text" beside them; choosing one
     makes "url.full contains <that text>".
3. Add `geo.city`, "is one of", type `åle`, then `oslo`.
   - "ÅLESUND" and "OSLO" are offered: the search ignores case and takes non-ASCII letters.
4. Add `user.id`, "is one of".
   - 50 values and "More values match: type more."; the list scrolls inside its box.

## 3. Editing and removing from the keyboard

1. With two chips, put the focus in the empty input and press Backspace.
   - The last chip leaves the row and becomes the draft, at its values (a single-value condition shows its
     value in the input).
2. Clear the input, press Backspace again.
   - A list operator's values leave one by one; then the operators are offered again; then the field name
     is back in the input.
3. Press Escape.
   - The list of choices closes; the draft stays. Press Escape again (or click the draft's ×, "Drop this
     condition"): the draft is dropped and the chip is back unchanged. The address did not change. A third
     Escape, with nothing left to close or drop, gives the focus to the list (to the services when shown).
4. Tab to a chip: Enter opens it for editing; Tab to its ×: Enter removes it (a history step), and the focus
   is in the condition box.
5. Edit "level is one of error" to "level is one of error, fatal" and press Enter.
   - One chip, in the same place, with both values. Adding "level is one of" again from the empty input
     starts from "error, fatal" (one condition per key and family).
6. In the fields panel, use a field's "add a condition" (+) button on `host.name`.
   - The builder opens at the operators of `host.name`, with the focus in its input.
7. Open `host.name`'s values in the fields panel, then add a condition on `host.name` with "is one of".
   - The values offered are the panel's, with their counts, and the note says "Values with their counts,
     from the fields panel, where this field is open." No `suggest` call is sent.
8. Open `user.id`'s values in the fields panel (its counts are partial: some files cannot count it), then add
   "user.id is one of".
   - One list: at most 50 counted values with their counts, then values found by a search without a count,
     then "no value". The note says that not every value could be counted. One `suggest` call is sent.

## 4. Free text

1. Open `BASE/?v=1&F`. Under the free text box one short line reads "Searches the body for text, ignoring
   case: slower over long ranges." The "i" beside it (Tab reaches it; Enter opens it) explains the rest
   (names are not searched; JSON bodies). Pressing Enter in the empty box adds no history step.
   - "Search" and "Clear" are there, disabled; they stay in place as text is typed, so nothing moves.
2. (Item: switches with no text.) With the box empty, press "All fields", then "Whole value".
   - Both show as pressed; the address does not change and the browser's Back button has no new step.
3. Type `timeout` (the line now names “timeout”), press Enter.
   - The address has `q=timeout&qs=all&qm=equals` in one history step; the chart and the list ask again.
4. Press "Contains".
   - Now a history step (the question changed); the line reads "Searches every field for “timeout”, ignoring
     case: slower over long ranges."
5. Type something else and press Escape.
   - The box returns to `timeout`; nothing is asked. Escape again gives the focus to the list.
6. Search for `say "hi" Ünïcode-Größe`, then press Back twice and Forward once.
   - The quotes and letters arrive whole in the address and the line; Back and Forward step through the
     three texts and switch settings in order.

## 5. Marks from the answers

The list and the statistics publish what their answers say into the shared `state/outcome.ts`.

1. Open `BASE/?v=1&F&w=regex,attributes.user.id,u.*&q=pay`.
   - The chip carries "searched" (the fake searches `user.id` by reading rows); its tooltip says "searched:
     slower over long ranges". The free text box shows "searched" too.
2. Open `BASE/?v=1&F&fake=failing&fail=bad_request&w=in,level,error`.
   - The chip has a red border and reads "simulated refusal of the first condition" beside it. The colour is
     not the only sign: the message is text.
   - Editing it sends a new query, which this scenario refuses again: the mark comes back with the new chip.
     That the old mark goes at once is checked by `QueryBar.test.tsx`.
3. Open `BASE/?v=1&F&w=in,level,error&w=regex,attributes.user.id,(` (a real invalid value).
   - Only the second chip is marked, with the plugin's message ("the regular expression does not compile:
     …"); the first stays plain.

## 6. Narrow windows

1. Open `BASE/checks/narrow.html?width=700&url=%2F%3Fv%3D1%26fakenow%3D1796020496789%26w%3Din%2Clevel%2Cerror`.
   - Chips and the input wrap; the completion list fits the frame (at most 92% of its width).
   - The free text box, its two switches and "Clear" wrap without running off the right edge.
   - (Item 21.) The query bar takes at most three lines at this width with one chip: chips and input, the
     text box with its buttons, and the one-line description.
2. The same with ten conditions (`level`, `service.name` with three values, `status_code`, `url.full`,
   `geo.city`, `host.name`, `http.route`, `user.id`, `k8s.namespace.name`, `scope.name`) and `q=timeout`.
   - The chips wrap onto five rows at 700 px (two at full width) and push the chart down by as much; nothing
     runs off the right edge. The shared address (`addressStore().link()`) holds the same conditions in the
     same order.

## 7. Refusals, clashes and many chips (second visit)

1. Open `BASE/?v=1&range=6h&w=regex,attributes.user.id,(`.
   - The chip reads "user.id matches (" and, in red, "Not a valid regular expression." with an "i" mark; the
     mark opens the agent's own message. The raw message is not on the chip.
2. Replace the condition with `body is at least abc` (a link with `w=gte,body,abc`).
   - The chip says "A comparison needs a number, and this value is not one."
3. A hand-edited link with an unknown field: `w=in,severity_texts,x`.
   - The chip says "This field cannot be used in a condition."
4. With `w=not_in,attributes.http.route,/a`, type `http.route`, Enter, and choose "is one of" by keyboard
   (Enter). Repeat by clicking "is one of" with the mouse.
   - The draft opens the existing condition under "is one of" with `/a` kept; its chip leaves the row. At the
     top of the completion list: "http.route already has a condition of this kind: editing it." Nothing is
     written until Enter or Apply; Escape gives back the first condition unchanged.
5. Open a link with ten conditions, at full width and at 700 px (`/checks/narrow.html?width=700&url=…`).
   - The chips take two rows, then scroll inside their box; the chart does not move down. Scroll the box to
     its end and type in "Add a condition": the completion list opens over the page, under the input,
     inside the window. Add an eleventh condition: it is scrolled into view, and the input keeps the focus.
   - Tab reaches every chip; a chip reached by Tab scrolls into view.
6. In the field names, each group of the list (Resource attributes, Record attributes, …) is a group named
   by its heading; screen readers hear the level once, not on every option.
