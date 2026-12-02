# Download

The matching records as NDJSON or CSV (design 3.11, inventory U45). `BASE` is the development server of
the walk. The links freeze the fake plugin's clock at `fakenow=1796020496789` (2026-11-30 06:34:56.789
UTC). `ONE` stands for the absolute range `1796016896-1796020497` (the hour up to that moment), `THREE` for
`1795761296-1796020497`.

Chrome has the File System Access API, so the dialog writes to a file as rows arrive; its save dialog
cannot be driven by the browser tools. To walk without it, run this in the console after each page load:
it stands in for the picker and keeps the bytes in `window.__files` (the rest of the download runs as
shipped):

```js
window.__files=[]; window.showSaveFilePicker=async(o)=>{const f={name:o.suggestedName,chunks:[],closed:false};
__files.push(f);return{name:o.suggestedName,createWritable:async()=>({write:async(b)=>{f.chunks.push(new Uint8Array(b))},
close:async()=>{f.closed=true}})}};
// the text of the last file:
new TextDecoder().decode(new Uint8Array(__files.at(-1).chunks.flatMap(c=>[...c])))
```

Read the console at every step: an error there fails the step.

## 1. NDJSON

1. Open `BASE/?v=1&fakenow=1796020496789&range=ONE&zone=utc&w=in,level,error`, click "Download" in the
   bar's tools area.
   - The wide dialog says what will be downloaded: "Range: 2026-11-30 05:34:56 UTC to 2026-11-30 06:34:57
     UTC, fixed when you start.", "Conditions: level is error.", "Count: 245 records match.", "File: NDJSON,
     newest first."
   - The formats (NDJSON selected), the order ("newest first (as the list)"), "NDJSON is always written with
     the exact values.", and "Rows are written to a file you choose, page by page as they arrive. It stops
     at 1,000,000 rows or 1 GB: the file then holds the rows up to that point, and the end says it is
     partial." with the line about values cut at 16 KiB. The button reads "Choose a file and start".
2. Start.
   - It ends with "Complete: every matching record, 245 rows (… MB), written to the file." and a toast
     "Download complete: 245 rows."
3. Check the file.
   - 245 lines, each one JSON object ending in a line feed; each has `resourceLogs[0].resource`,
     `scopeLogs[0].scope` and one `logRecords` entry; `severityNumber` and `flags` are numbers,
     `timeUnixNano` a string; times go from newest to oldest.

## 2. CSV, its columns and the apostrophe rule

1. Show `host.name` as a column (value menu, "Show as column"), set the list to oldest first, open
   "Download", choose CSV.
   - Columns: time (UTC), level, service, message, host.name, all checked; "File:" lists them. Untick
     "level": the list follows. "oldest first (as the list)" is selected.
   - "Exact values (no apostrophe before =, +, - or @)" is off, with "A value that starts with =, +, - or @ gets a leading apostrophe, so that a
     spreadsheet does not run it as a formula." Ticking it changes the line to "Values are written exactly
     as sent. A spreadsheet may run …".
2. Start and check the file.
   - The header is `time (UTC),service,message,resource.attributes.host.name`; times read like
     `2026-11-30T05:35:51.577123456Z`, oldest first; lines end in CRLF; a message with commas, quotes or
     line breaks is quoted with quotes doubled (stack traces stay in one quoted cell); header plus one
     record per match.
   - The fake's data has no value starting with `=`, `+`, `-` or `@`. To see the rule on the page's own
     code: `(await import('/src/features/download/encode.ts')).csvField('=1+1')` gives `'=1+1`, and with
     `true` as second argument `=1+1`.
3. Untick every column.
   - The start button is disabled.

## 3. A large range: pause, stop, the bar

1. Open the page with `range=THREE&fake=slow` and no condition, start an NDJSON download.
   - Progress reads like "1,500 rows, 3 MB written; back to …" and a time left ("about 3 min left"),
     falling as pages arrive.
2. Close the dialog (Escape).
   - The bar's button reads "Download…" with a thin progress bar, at the same width as "Download"; nothing in
     the bar moves. Its accessible name says how many rows are written.
3. Open the dialog, click "Pause".
   - "Paused before the next page. What was written stays; the file stays open."; progress stops; the bar's
     button reads "Paused".
4. Click "Resume", then "Stop (keeps what was written)".
   - "Stopped by you: the file is partial. N rows (…) written to the file." and a toast; the file holds
     exactly N lines, each a whole JSON object.
5. Click "New download".
   - The setup returns.

## 4. The ceiling

1. The ceilings (1,000,000 rows or 1 GB on disk; 100,000 rows or 100 MB in memory) are beyond the fake's
   data in a walk; the unit tests cover them. When the count is larger than the ceiling, the dialog's
   "Count:" line says the file will stop at it.

## 5. Busy, failing, live

1. `&fake=busy` with `range=ONE&w=in,level,error`: "waiting: the plugin is busy (attempt 1)", "(attempt 2)",
   then complete with 245 rows.
2. `&fake=failing` with `range=THREE`: the first page is written, then "retrying after a failure (attempt
   1)" … "(attempt 4)", then "Failed: The agent answered with an error: … The file is partial: 500 rows (…)
   written to the file. What was written stays valid: every row in it is whole." The file holds 500 whole
   rows.
3. `&fake=failing&fail=unauthorized`: "Failed: The agent did not accept the token of this page: it may have expired. The file is partial:
   0 rows …".
4. `BASE/?v=1&range=15m&zone=utc&fake=live` (live on), open "Download".
   - "Range: the last 15 minutes up to the moment you start, fixed then.", "The page follows live: lines that
     arrive after you start are not in the file.", "Count: N records match now. Lines that arrive before you
     start are in the file too." (N the page's count, "(still counting)" after "now" while it counts).
   - After starting, the dialog names the fixed range, ending at the moment of the click.
5. Cancel the file picker (with the real picker).
   - Nothing starts; the setup stays.

## 6. Issues and cut values

1. Download over `THREE` with no condition.
   - Below the end, amber lines name the files that could not be read and those only in remote storage,
     each starting "Among the files the download has read: …"; a line says how many values are cut at 16
     KiB in the file.
2. Click "New download": the format chosen for the download before (CSV, say) is chosen again.

## 7. Narrow, keyboard, themes

1. Open `BASE/checks/narrow.html?width=700&url=/%3Fv%3D1%26fakenow%3D1796020496789%26range%3DONE%26zone%3Dutc`,
   open "⋯", click "Download".
   - The dialog opens (it lives apart from the menu, which closes).
2. Tab to "Download", Enter; choose the format with the arrow keys, Tab to the start button, Enter; Escape
   closes the dialog while the download goes on.
3. In dark colours, the dialog reads well.

## 8. Second visit: the apostrophe rule on the fake's data

1. `range=3d&zone=utc&w=in,attributes.lab.case,formula-values` with the columns `sheet.formula`, `phone`,
   `balance.delta`, `mention` shown; the stand-in for the picker installed; download CSV, then "New
   download", CSV again with "Exact values (…)" ticked.
   - Both files have 73 lines (header, 71 records, the final CRLF). They differ only in the leading
     apostrophes: 284 of them, four per record (`'=HYPERLINK(…)` inside its quotes, `'+1 555 …`, `'-55.84`,
     `'@oncall-4`).

## Usability pass 2

1. Beside Format, "Rows": "All matching, up to 1,000,000" (100,000 in memory) or "The first [1000] rows".
   - Typing in the number box chooses it; 0, a fraction or more than the ceiling disables Start with "A whole
     number from 1 to …". The summary's "File:" line ends with ", the first N rows".
   - The download stops after N rows: "Done: the first N rows (…), as asked, …. More records match." It is
     not called partial. With fewer matching records it ends "Complete".
2. Switch the format between NDJSON and CSV: the dialog keeps its height (the CSV choices stay laid out,
   hidden, under NDJSON).
