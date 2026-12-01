# Download

The matching records as NDJSON or CSV (design 3.11, inventory U45). `BASE` is the development server of
the walk. The links freeze the fake plugin's clock at `fakenow=1796020496789` (2026-11-30 06:34:56.789
UTC). `ONE` stands for the absolute range `1796016896-1796020497` (the hour up to that moment), `THREE` for
`1795761296-1796020497`.

Chrome has the File System Access API, so the dialog writes to a file as rows arrive. To see the other
way, run the same steps in a browser without it (Firefox), or note that the unit tests cover it.

Read the console at every step: an error there fails the step.

## 1. NDJSON, written to a file

1. Open `BASE/?v=1&fakenow=1796020496789&range=ONE&zone=utc&w=in,level,error`, click "Download".
   - The dialog reads "The records of the current question: <window> with its condition and text as they
     are", the formats (NDJSON selected), the order ("newest first (as the list)" selected), and "Rows are
     written to a file you choose, page by page as they arrive. It stops at 1,000,000 rows or 1 GB." and
     that values longer than 16 KiB are written cut.
   - The button reads "Choose a file and start".
2. Click it; save as a new file.
   - Progress reads like "1,234 rows, 2.1 MB; back to 2026-11-30 06:01:02.123 UTC", growing.
   - It ends with "Complete: every matching record, N rows (… MB), written to the file." N equals the
     chart's total for the same question.
3. Open the file.
   - One JSON object per line; each has `resourceLogs[0].resource`, `scopeLogs[0].scope` and one
     `logRecords` entry, the same shape as the record panel's OTLP view for that record.
   - Times go from newest to oldest.

## 2. CSV with columns, the list's order

1. Show `host.name` as a column (value menu, "Show as column"), set the list to oldest first.
2. Open "Download", choose CSV.
   - Columns: time (UTC), level, service, message, host.name, all checked. Untick "level".
   - The order "oldest first (as the list)" is selected.
3. Start, save, open the file.
   - The header is `time (UTC),service,message,resource.attributes.host.name`. Times go from oldest to
     newest. A message with commas, quotes or line breaks is quoted, with quotes doubled; a stack trace
     stays in one quoted cell.
   - A spreadsheet opens it with one record per row.
4. Untick every column.
   - The start button is disabled.

## 3. Stop

1. Open the page of 1.1 with `range=THREE` and no condition, start an NDJSON download.
2. Close the dialog while it runs.
   - The bar's button reads "Downloading: N rows" and grows.
3. Open the dialog, click "Stop (keeps what was written)".
   - "Stopped by you: the file is partial. N rows (…) written to the file."
   - The file holds exactly N lines, each a whole JSON object.
4. Click "New download".
   - The setup returns.

## 4. The ceiling

1. A ceiling of 1,000,000 rows is beyond the fake's data. To see it, run a download over `THREE` in a
   browser without the File System Access API (ceiling 100,000 rows or 100 MB): it ends with "Stopped at the
   ceiling of 100,000 rows: the file is partial." if the question has more rows, or "Complete" if not.
   The unit tests cover both ceilings.

## 5. Slow, busy, failing

1. `&fake=slow`: each page takes about a second; progress grows page by page; Stop works between pages and
   during one.
2. `&fake=busy`: the dialog shows "waiting: the plugin is busy (attempt 1)" and "(attempt 2)" before pages,
   and the download completes with the same N as without `busy`.
3. `&fake=failing` (continuations fail): the first page is written, then "retrying after a failure
   (attempt 1)" … and after the automatic attempts "Failed: The agent answered HTTP 500: … The file is
   partial: 500 rows (…) written to the file."
4. `&fake=failing&fail=unauthorized`: "Failed: The agent refused the token (HTTP 401). The file is partial:
   0 rows …".
5. Cancel the file picker.
   - Nothing starts; the setup stays.

## 6. Issues and cut values

1. Download over `THREE` with no condition.
   - Below the end, amber "incomplete:" lines name the files that could not be read and those only in
     remote storage; a line says how many values are cut at 16 KiB in the file.

## 7. Keyboard and themes

1. Tab to "Download", Enter; choose the format with the arrow keys, Tab to the start button, Enter; Escape
   closes the dialog while the download goes on.
2. In dark colours, the dialog reads well.
