// Download (design 3.11, inventory U45): the matching records of the current question as NDJSON (OTLP JSON,
// one record per line) or as CSV with chosen columns, fetched page by page. An action in the bar that opens
// a dialog; the download keeps running when the dialog closes, and the button shows how far it is.

import { useState } from 'react';
import { usePartsEnv } from '../../api/useParts';
import type { Direction, Query } from '../../api/wire';
import { TimeText } from '../../components/TimeText';
import { Dialog, DialogContent, DialogTrigger } from '../../components/ui/Dialog';
import { issueWords, num } from '../../lib/coverage';
import { shortName } from '../../lib/fieldpath';
import { formatSeconds, zoneLabel, type Zone } from '../../lib/time';
import { useQuery } from '../../state/query';
import { useAddress } from '../../state/store';
import { downloadController, useDownload, type DownloadController, type DownloadState } from './controller';
import { FIXED_COLUMNS, columnTitle, fileName, MIME, type Column, type Format } from './encode';
import { canWriteToDisk, memorySink, pickDiskSink, saveBlob, type Saver, type Sink } from './sinks';
import { directionWords, endWords, progressWords, wayWords } from './words';

export function DownloadButton() {
  const state = useDownload();
  const [open, setOpen] = useState(false);
  const label = state.kind === 'running' ? `Downloading: ${num(state.progress.rows)} rows` : 'Download';
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger className="rounded border border-line px-1.5" data-testid="download-open" aria-live="polite">
        {label}
      </DialogTrigger>
      <DialogContent title="Download the matching records">{open ? <DownloadPanel /> : null}</DialogContent>
    </Dialog>
  );
}

export function DownloadPanel({ controller = downloadController(), save = saveBlob, disk = canWriteToDisk() }: { controller?: DownloadController; save?: Saver; disk?: boolean }) {
  const state = useDownload(controller);
  if (state.kind === 'idle') return <Setup controller={controller} save={save} disk={disk} />;
  return <Status state={state} controller={controller} />;
}

function windowWords(q: Query, zone: Zone): string {
  return `${formatSeconds(q.after, zone)} to ${formatSeconds(q.before, zone)} ${zoneLabel(zone, q.before * 1000)}`;
}

function Setup({ controller, save, disk }: { controller: DownloadController; save: Saver; disk: boolean }) {
  const query = useQuery();
  const { zone, order, cols } = useAddress();
  const { transport } = usePartsEnv();
  const [format, setFormat] = useState<Format>('ndjson');
  const [direction, setDirection] = useState<Direction>(order === 'oldest' ? 'forward' : 'backward');
  const [off, setOff] = useState<ReadonlySet<string>>(() => new Set());
  const [problem, setProblem] = useState<string | null>(null);
  const all: Column[] = [...FIXED_COLUMNS, ...cols.map((path) => ({ path }))];
  const idOf = (c: Column) => (typeof c === 'string' ? c : `path:${c.path}`);
  const columns = all.filter((c) => !off.has(idOf(c)));
  const conditions = query.where.length + (query.text ? 1 : 0);

  const start = async () => {
    setProblem(null);
    const name = fileName(format, query.after, query.before);
    let sink: Sink | null;
    try {
      // Asked within the click: the browser shows its file picker only then.
      sink = disk ? await pickDiskSink(name, MIME[format], format) : memorySink(name, MIME[format], save);
    } catch (e) {
      setProblem(`The file could not be opened: ${e instanceof Error ? e.message : String(e)}`);
      return;
    }
    if (!sink) return;
    void controller.start({ query, direction, format, columns }, sink, transport);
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
      <p className="text-xs text-muted">
        The records of the current question: {windowWords(query, zone)}
        {conditions > 0 ? `, with its ${conditions === 1 ? 'condition' : `${num(conditions)} conditions`} and text as they are` : ', every record'}. The
        download keeps this question if the page asks another.
      </p>
      <fieldset className="flex flex-col gap-1">
        <legend className="font-semibold">Format</legend>
        <label className="flex items-center gap-2">
          <input type="radio" name="format" checked={format === 'ndjson'} onChange={() => setFormat('ndjson')} />
          NDJSON: one OTLP JSON record per line, with its resource and scope
        </label>
        <label className="flex items-center gap-2">
          <input type="radio" name="format" checked={format === 'csv'} onChange={() => setFormat('csv')} data-testid="format-csv" />
          CSV with the columns below
        </label>
      </fieldset>
      {format === 'csv' ? (
        <fieldset className="flex flex-col gap-1" data-testid="download-columns">
          <legend className="font-semibold">Columns</legend>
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
          <span className="text-xs text-muted">A field with several values is written as a JSON array. The list&apos;s columns are offered here.</span>
        </fieldset>
      ) : null}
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
      <p className="text-xs" data-testid="download-way">
        {wayWords(disk ? 'disk' : 'memory')} Values longer than 16 KiB arrive cut and are written cut.
      </p>
      {problem ? (
        <p role="alert" className="text-xs text-red-700 dark:text-red-300">
          {problem}
        </p>
      ) : null}
      <div>
        <button type="submit" className="rounded border border-accent bg-accent px-2 py-0.5 text-accent-fg disabled:opacity-50" disabled={format === 'csv' && columns.length === 0} data-testid="download-start">
          {disk ? 'Choose a file and start' : 'Start'}
        </button>
      </div>
    </form>
  );
}

function Status({ state, controller }: { state: Exclude<DownloadState, { kind: 'idle' }>; controller: DownloadController }) {
  const { zone } = useAddress();
  const p = state.progress;
  const issues = p.issues.map((i) => issueWords(i)).filter((x): x is string => x !== null);
  const waiting = p.waiting;
  return (
    <div className="flex flex-col gap-2 text-sm" data-testid="download-status" data-state={state.kind} data-end={state.kind === 'ended' ? state.end.kind : ''}>
      <p className="text-xs text-muted">
        {state.spec.format === 'ndjson' ? 'NDJSON' : 'CSV'}, {directionWords(state.spec.direction)}, into {state.sink.kind === 'disk' ? `the file ${state.sink.name}` : `memory, saved as ${state.sink.name} at the end`}.
      </p>
      <p className="tabular-nums" data-testid="download-progress" aria-live="polite">
        {progressWords(p)}
        {p.reached ? (
          <>
            {state.spec.direction === 'backward' ? '; back to ' : '; up to '}
            <TimeText ns={BigInt(p.reached)} zone={zone} />
          </>
        ) : null}
      </p>
      {state.kind === 'running' && waiting ? (
        <p className="text-xs text-muted" data-testid="download-waiting">
          {waiting.kind === 'busy' ? `waiting: the plugin is busy (attempt ${waiting.attempt})` : `retrying after a failure (attempt ${waiting.attempt})`}
        </p>
      ) : null}
      {state.kind === 'running' ? (
        <div>
          <button type="button" className="rounded border border-line px-2 py-0.5" onClick={() => controller.stop()} data-testid="download-stop">
            Stop (keeps what was written)
          </button>
        </div>
      ) : (
        <>
          <p data-testid="download-end" className={state.end.kind === 'complete' ? '' : 'text-amber-800 dark:text-amber-200'}>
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
            <li key={i}>incomplete: {i}</li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
