// Download (design 3.11, inventory U45): the matching records of the current question as NDJSON (OTLP JSON,
// one record per line) or as CSV with chosen columns, fetched page by page. A button in the bar's `tools`
// area (the "⋯" menu on narrow windows) opens the wide dialog, which lives in the always-mounted `notice`
// slot; the download keeps running when the dialog closes, and the button shows how far it is without
// changing its width.

import { useState } from 'react';
import { usePartsEnv } from '../../api/useParts';
import type { Direction, Query } from '../../api/wire';
import { TimeText } from '../../components/TimeText';
import { Dialog, DialogContent } from '../../components/ui/Dialog';
import { num, plural, scopedIssueLines } from '../../lib/coverage';
import { shortName } from '../../lib/fieldpath';
import { formatSeconds, zoneLabel, type Zone } from '../../lib/time';
import { resolveRange, type Address } from '../../state/address';
import { describeCondition, queryOf, useQuery } from '../../state/query';
import { useQuestionTotal } from '../../state/stats';
import { addressStore, useAddress } from '../../state/store';
import { downloadController, openDownloadDialog, useDownload, useDownloadDialog, type DownloadController, type DownloadState } from './controller';
import { FIXED_COLUMNS, columnTitle, fileName, MIME, type Column, type Format } from './encode';
import { capOf, timeLeft } from './run';
import { CEILINGS, canWriteToDisk, memorySink, pickDiskSink, saveBlob, type Saver, type Sink } from './sinks';
import { bytesWords, countWords, directionWords, endWords, leftWordsOf, liveCountWords, progressWords, wayWords } from './words';

/** The button in the bar: one width whatever the state; a thin bar under its word shows the progress. */
export function DownloadButton() {
  const state = useDownload();
  const running = state.kind === 'running';
  const p = running ? state.progress : null;
  const label = running ? `Download: ${num(p!.rows)} rows written${state.paused ? ', paused' : ''}. Open the download` : 'Download the matching records';
  const fraction = running && state.spec.total ? Math.min(1, p!.rows / Math.min(state.spec.total, capOf(state.spec, CEILINGS[state.sink.kind]).rows)) : null;
  return (
    <button
      type="button"
      className="relative h-7 w-[5.5rem] overflow-hidden rounded border border-line px-1.5"
      onClick={() => openDownloadDialog(true)}
      aria-haspopup="dialog"
      aria-label={label}
      title={label}
      data-testid="download-open"
      data-running={running}
    >
      {running ? (state.paused ? 'Paused' : 'Download…') : 'Download'}
      {running ? (
        <span aria-hidden className="absolute inset-x-0 bottom-0 h-0.5 bg-line">
          <span className={`block h-full bg-accent ${fraction === null ? 'w-1/3 animate-pulse' : ''}`} style={fraction === null ? undefined : { width: `${fraction * 100}%` }} />
        </span>
      ) : null}
    </button>
  );
}

/** The dialog, mounted in the `notice` slot so that it survives the narrow windows' menu closing. */
export function DownloadDialog() {
  const open = useDownloadDialog();
  return (
    <Dialog open={open} onOpenChange={openDownloadDialog}>
      {open ? (
        <DialogContent title="Download the matching records" size="wide">
          <DownloadPanel />
        </DialogContent>
      ) : null}
    </Dialog>
  );
}

export function DownloadPanel({ controller = downloadController(), save = saveBlob, disk = canWriteToDisk() }: { controller?: DownloadController; save?: Saver; disk?: boolean }) {
  const state = useDownload(controller);
  if (state.kind === 'idle') return <Setup controller={controller} save={save} disk={disk} />;
  return <Status state={state} controller={controller} />;
}

export function windowWords(q: Pick<Query, 'after' | 'before'>, zone: Zone): string {
  return `${formatSeconds(q.after, zone)} ${zoneLabel(zone, q.after * 1000)} to ${formatSeconds(q.before, zone)} ${zoneLabel(zone, q.before * 1000)}`;
}

/** The conditions and the text in the chips' words; "every record" when there are none. */
export function conditionWords(a: Pick<Address, 'w' | 'q' | 'qm' | 'qs'>): string[] {
  const out = a.w.map((c) => {
    const d = describeCondition(c);
    const values = d.values.map((v) => (v === null ? 'no value' : v)).join(', ');
    return [d.name, d.verb, values, d.suffix].filter((x) => x !== null && x !== '').join(' ');
  });
  if (a.q !== '') out.push(`${a.qs === 'body' ? 'the body' : 'any field'} ${a.qm === 'equals' ? 'equals' : 'contains'} “${a.q}”`);
  return out;
}

/** A relative range's length in words: "15 minutes", "7 days". */
export function spanWords(seconds: number): string {
  if (seconds % 86400 === 0) return plural(seconds / 86400, 'day');
  if (seconds % 3600 === 0) return plural(seconds / 3600, 'hour');
  if (seconds % 60 === 0) return plural(seconds / 60, 'minute');
  return plural(seconds, 'second');
}

/** The rows typed: a whole number from 1 to the ceiling, else `null`. */
export function askedRows(text: string, ceiling: number): number | null {
  const n = Number(text.trim());
  return text.trim() !== '' && Number.isInteger(n) && n >= 1 && n <= ceiling ? n : null;
}

/** The page follows live: a relative range that is not paused. */
const isLive = (a: Address) => a.range.kind === 'relative' && !a.paused;

function Setup({ controller, save, disk }: { controller: DownloadController; save: Saver; disk: boolean }) {
  const query = useQuery();
  const address = useAddress();
  const { zone, order, cols } = address;
  const total = useQuestionTotal();
  const { transport } = usePartsEnv();
  // A new download starts from the format of the last one.
  const [format, setFormat] = useState<Format>(() => controller.lastFormat() ?? 'ndjson');
  const [direction, setDirection] = useState<Direction>(order === 'oldest' ? 'forward' : 'backward');
  const [exact, setExact] = useState(false);
  const [off, setOff] = useState<ReadonlySet<string>>(() => new Set());
  const [problem, setProblem] = useState<string | null>(null);
  // Every matching record up to the ceiling, or the first N in the chosen order.
  const [some, setSome] = useState(false);
  const [count, setCount] = useState('1000');
  const all: Column[] = [...FIXED_COLUMNS, ...cols.map((path) => ({ path }))];
  const idOf = (c: Column) => (typeof c === 'string' ? c : `path:${c.path}`);
  const columns = all.filter((c) => !off.has(idOf(c)));
  const conditions = conditionWords(address);
  const live = isLive(address);
  const kind: Sink['kind'] = disk ? 'disk' : 'memory';
  const ceilingRows = CEILINGS[kind].rows;
  const asked = some ? askedRows(count, ceilingRows) : null;
  const badCount = some && asked === null;

  const start = async () => {
    setProblem(null);
    // While live, the range is taken as it is at the click; it does not move after.
    const s = addressStore().get();
    const q = live ? queryOf(s.address, resolveRange(s.address.range, addressStore().now())) : query;
    const name = fileName(format, q.after, q.before);
    let sink: Sink | null;
    try {
      // Asked within the click: the browser shows its file picker only then.
      sink = disk ? await pickDiskSink(name, MIME[format], format) : memorySink(name, MIME[format], save);
    } catch (e) {
      setProblem(`The file could not be opened: ${e instanceof Error ? e.message : String(e)}`);
      return;
    }
    if (!sink) return;
    const known = total.done && !live ? total.total : null;
    void controller.start({ query: q, direction, format, columns, exact: format === 'csv' && exact, total: known, rows: asked }, sink, transport);
  };

  return (
    <form
      className="flex flex-col gap-3 text-sm"
      data-testid="download-setup"
      onSubmit={(e) => {
        e.preventDefault();
        void start();
      }}
    >
      <section className="flex flex-col gap-0.5 rounded border border-line p-2 text-xs" aria-label="What will be downloaded" data-testid="download-what">
        <p>
          <span className="font-semibold">Range: </span>
          {live && address.range.kind === 'relative'
            ? `the last ${spanWords(address.range.seconds)} up to the moment you start, fixed then.`
            : `${windowWords(query, zone)}, fixed when you start.`}
        </p>
        {live ? <p data-testid="download-live">The page follows live: lines that arrive after you start are not in the file.</p> : null}
        <p>
          <span className="font-semibold">Conditions: </span>
          {conditions.length === 0 ? 'none, every record of the range.' : `${conditions.join('; ')}.`}
        </p>
        <p data-testid="download-count">
          <span className="font-semibold">Count: </span>
          {live ? liveCountWords(total.total, total.done, kind) : countWords(total.total, total.done, kind)}
        </p>
        <p>
          <span className="font-semibold">File: </span>
          {format === 'ndjson'
            ? 'NDJSON'
            : `CSV with the columns ${columns.length === 0 ? '(none chosen)' : columns.map((c) => (typeof c === 'string' ? columnTitle(c) : shortName(c.path))).join(', ')}`}
          , {directionWords(direction)}
          {asked !== null ? `, the first ${plural(asked, 'row')}` : ''}.
        </p>
      </section>
      <div className="flex flex-wrap gap-x-8 gap-y-3">
        <fieldset className="flex flex-col gap-1">
          <legend className="font-semibold">Format</legend>
          <label className="flex items-center gap-2">
            <input type="radio" name="format" checked={format === 'ndjson'} onChange={() => setFormat('ndjson')} data-testid="format-ndjson" />
            NDJSON: one OTLP JSON record per line, with its resource and scope
          </label>
          <label className="flex items-center gap-2">
            <input type="radio" name="format" checked={format === 'csv'} onChange={() => setFormat('csv')} data-testid="format-csv" />
            CSV with the columns below
          </label>
        </fieldset>
        <fieldset className="flex flex-col gap-1" data-testid="download-rows">
          <legend className="font-semibold">Rows</legend>
          <label className="flex items-center gap-2">
            <input type="radio" name="rows" checked={!some} onChange={() => setSome(false)} />
            All matching, up to {num(ceilingRows)}
          </label>
          <label className="flex items-center gap-2">
            <input type="radio" name="rows" checked={some} onChange={() => setSome(true)} data-testid="rows-some" />
            The first
            <input
              type="number"
              min={1}
              max={ceilingRows}
              step={1}
              className="w-24 rounded border border-line bg-bg px-1 tabular-nums"
              aria-label="How many rows"
              aria-invalid={badCount}
              value={count}
              onFocus={() => setSome(true)}
              onChange={(e) => {
                setCount(e.target.value);
                setSome(true);
              }}
              data-testid="rows-count"
            />
            rows
          </label>
          {badCount ? (
            <span role="alert" className="text-xs text-red-700 dark:text-red-300">
              A whole number from 1 to {num(ceilingRows)}.
            </span>
          ) : null}
        </fieldset>
        <fieldset className="flex flex-col gap-1">
          <legend className="font-semibold">Order</legend>
          {(['backward', 'forward'] as const).map((d) => (
            <label key={d} className="flex items-center gap-2">
              <input type="radio" name="direction" checked={direction === d} onChange={() => setDirection(d)} />
              {directionWords(d)}
              {(d === 'forward') === (order === 'oldest') ? ' (as the list)' : ''}
            </label>
          ))}
        </fieldset>
      </div>
      {/* Both stay laid out in one cell, the other hidden, so that the dialog keeps its height across formats. */}
      <div className="grid">
        <fieldset
          className={`col-start-1 row-start-1 flex flex-col gap-1 ${format === 'csv' ? '' : 'invisible'}`}
          data-testid="download-columns"
          disabled={format !== 'csv'}
          aria-hidden={format !== 'csv'}
          inert={format !== 'csv'}
        >
          <legend className="font-semibold">Columns</legend>
          <div className="flex flex-wrap gap-x-4 gap-y-1" data-testid="download-column-list">
            {all.map((c) => (
              <label key={idOf(c)} className="flex items-center gap-2" title={typeof c === 'string' ? undefined : c.path}>
                <input
                  type="checkbox"
                  checked={!off.has(idOf(c))}
                  onChange={() =>
                    setOff((o) => {
                      const n = new Set(o);
                      if (n.has(idOf(c))) n.delete(idOf(c));
                      else n.add(idOf(c));
                      return n;
                    })
                  }
                />
                {typeof c === 'string' ? columnTitle(c) : shortName(c.path)}
              </label>
            ))}
          </div>
          <span className="text-xs text-muted">
            Times are in UTC with the zone written (Z). A field with several values is written as a JSON array. The list&apos;s columns are offered here.
          </span>
          <label className="mt-1 flex items-center gap-2">
            <input type="checkbox" checked={exact} onChange={(e) => setExact(e.target.checked)} data-testid="download-exact" />
            Exact values (no apostrophe before =, +, - or @)
          </label>
          <span className="text-xs text-muted" data-testid="download-exact-words">
            {exact
              ? 'Values are written exactly as sent. A spreadsheet may run a value that starts with =, +, - or @ as a formula.'
              : 'A value that starts with =, +, - or @ gets a leading apostrophe, so that a spreadsheet does not run it as a formula.'}
          </span>
        </fieldset>
        {format === 'csv' ? null : <p className="col-start-1 row-start-1 text-xs text-muted">NDJSON is always written with the exact values.</p>}
      </div>
      <p className="text-xs" data-testid="download-way">
        {wayWords(kind)} Values longer than 16 KiB arrive cut and are written cut.
      </p>
      {problem ? (
        <p role="alert" className="text-xs text-red-700 dark:text-red-300">
          {problem}
        </p>
      ) : null}
      <div>
        <button type="submit" className="rounded border border-accent bg-accent px-2 py-0.5 text-accent-fg disabled:opacity-50" disabled={(format === 'csv' && columns.length === 0) || badCount} data-testid="download-start">
          {disk ? 'Choose a file and start' : 'Start'}
        </button>
      </div>
    </form>
  );
}

function Status({ state, controller }: { state: Exclude<DownloadState, { kind: 'idle' }>; controller: DownloadController }) {
  const { zone } = useAddress();
  const p = state.progress;
  const issues = scopedIssueLines(p.issues, 'downloaded');
  const waiting = p.waiting;
  const running = state.kind === 'running';
  const paused = running && state.paused;
  const ceiling = CEILINGS[state.sink.kind];
  const left = running && !paused ? timeLeft(p, state.spec, capOf(state.spec, ceiling)) : null;
  const asked = state.spec.rows ?? null;
  return (
    <div className="flex flex-col gap-2 text-sm" data-testid="download-status" data-state={state.kind} data-paused={paused} data-end={state.kind === 'ended' ? state.end.kind : ''}>
      <p className="text-xs text-muted" data-testid="download-what-running">
        {windowWords(state.spec.query, zone)} (fixed at the start); {state.spec.format === 'ndjson' ? 'NDJSON' : `CSV${state.spec.exact ? ', exact values' : ''}`},{' '}
        {directionWords(state.spec.direction)}, into {state.sink.kind === 'disk' ? `the file ${state.sink.name}` : `memory, saved as ${state.sink.name} at the end`}
        {state.spec.total !== null ? `; ${num(state.spec.total)} records match` : ''}.{' '}
        {asked !== null && asked <= ceiling.rows ? `It stops after the first ${num(asked)} rows or at ${bytesWords(ceiling.bytes)}.` : `It stops at ${num(ceiling.rows)} rows or ${bytesWords(ceiling.bytes)}.`}
      </p>
      {/* Not a live region: the numbers change with every page. The end is said in a toast. */}
      <p className="tabular-nums" data-testid="download-progress">
        {progressWords(p)} written
        {p.reached ? (
          <>
            {state.spec.direction === 'backward' ? '; back to ' : '; up to '}
            <TimeText ns={BigInt(p.reached)} zone={zone} />
          </>
        ) : null}
      </p>
      {running ? (
        <p className="text-xs text-muted" data-testid="download-left">
          {paused ? 'Paused before the next page. What was written stays; the file stays open.' : leftWordsOf(left, p, state.sink.kind, asked)}
        </p>
      ) : null}
      {running && waiting && !paused ? (
        <p className="text-xs text-muted" data-testid="download-waiting">
          {waiting.kind === 'busy' ? `waiting: the plugin is busy (attempt ${waiting.attempt})` : `retrying after a failure (attempt ${waiting.attempt})`}
        </p>
      ) : null}
      {running ? (
        <div className="flex gap-2">
          {paused ? (
            <button type="button" className="rounded border border-line px-2 py-0.5" onClick={() => controller.resume()} data-testid="download-resume">
              Resume
            </button>
          ) : (
            <button type="button" className="rounded border border-line px-2 py-0.5" onClick={() => controller.pause()} data-testid="download-pause">
              Pause
            </button>
          )}
          <button type="button" className="rounded border border-line px-2 py-0.5" onClick={() => controller.stop()} data-testid="download-stop">
            Stop (keeps what was written)
          </button>
        </div>
      ) : (
        <>
          <p data-testid="download-end" className={state.end.kind === 'complete' || state.end.kind === 'count' ? '' : 'text-amber-800 dark:text-amber-200'}>
            {endWords(state.end, p, state.sink.kind)}
          </p>
          <div>
            <button type="button" className="rounded border border-line px-2 py-0.5" onClick={() => controller.reset()} data-testid="download-again">
              New download
            </button>
          </div>
        </>
      )}
      {p.cutValues > 0 ? (
        <p className="text-xs text-muted" data-testid="download-cut">
          {num(p.cutValues)} {p.cutValues === 1 ? 'value is' : 'values are'} cut at 16 KiB in the file, as the plugin sent them.
        </p>
      ) : null}
      {issues.length > 0 ? (
        <ul className="text-xs text-amber-800 dark:text-amber-300" data-testid="download-issues" aria-label="Incomplete">
          {issues.map((i) => (
            <li key={i}>{i}</li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
