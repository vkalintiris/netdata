# Check lists for the browser

The lab has no automated browser tests. What only a browser can show is in these check lists.

- An agent walks a list through Claude in Chrome. Only one agent uses Chrome at a time.
- Each list is one area. `foundation.md` is the foundation's. Each feature adds its own file
  (`checks/<feature>.md`) and keeps it current.
- Each step says what to do and what you must see. Read the browser console as well: an error there is a
  failure of the step.
- Run the development server on its own port, for example `pnpm exec vite --port 8096 --strictPort --bypass-lock`
  (Vite refuses a second server for the same directory without `--bypass-lock`; the user's server runs on 8095). Record
  its PID and stop it by that PID when you are done. Open a new tab for the page and close only that tab.
- Most steps freeze the fake plugin's clock with `fakenow`, so that the numbers are the same on each walk.
  The links below use `fakenow=1796020496789` (2026-11-30 06:34:56 UTC) and the absolute range
  `1795761296-1796020497` (three days up to that moment). `BASE` stands for `http://127.0.0.1:8096`.
