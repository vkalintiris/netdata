// Choosing the range (design 3.1): presets, a typed relative range, an absolute range with seconds in
// the zone of display.

import { useState } from 'react';
import type { Window } from '../../api/wire';
import { formatSeconds, zoneLabel, type Zone } from '../../lib/time';
import { PRESETS, parseSpan, type Range } from '../../state/address';
import { humanSpan, INSTANT_HINT, parseAbsolute, parseTypedSpan } from './parse';

const field = 'w-full rounded border border-line bg-bg px-1.5 py-0.5 font-mono text-sm';

export function RangePanel({ range, window: w, zone, onPick }: { range: Range; window: Window; zone: Zone; onPick: (r: Range) => void }) {
  const [span, setSpan] = useState('');
  const [spanError, setSpanError] = useState<string | null>(null);
  const [from, setFrom] = useState(() => formatSeconds(w.after, zone));
  const [to, setTo] = useState(() => formatSeconds(w.before, zone));
  const [absError, setAbsError] = useState<string | null>(null);
  // Each end with its own offset: a daylight-saving change may lie between them.
  const fromLabel = zoneLabel(zone, w.after * 1000);
  const toLabel = zoneLabel(zone, w.before * 1000);

  const applySpan = () => {
    const s = parseTypedSpan(span);
    if (s === null) return setSpanError('Write a number and a unit: 90m, 3h, 2d, or 45 minutes.');
    onPick({ kind: 'relative', seconds: s });
  };
  const applyAbsolute = () => {
    const p = parseAbsolute(from, to, zone);
    if (!p.ok) return setAbsError(p.error);
    onPick({ kind: 'absolute', ...p.value });
  };

  return (
    <div className="flex w-[min(90vw,22rem)] flex-col gap-3" data-testid="range-panel">
      <div role="group" aria-label="Presets" className="grid grid-cols-3 gap-1">
        {PRESETS.map((p) => {
          const seconds = parseSpan(p)!;
          const on = range.kind === 'relative' && range.seconds === seconds;
          return (
            <button
              key={p}
              type="button"
              aria-pressed={on}
              className={`rounded border px-1.5 py-0.5 text-left ${on ? 'border-accent bg-accent text-accent-fg' : 'border-line'}`}
              onClick={() => onPick({ kind: 'relative', seconds })}
            >
              Last {humanSpan(seconds)}
            </button>
          );
        })}
      </div>

      <form
        className="flex flex-col gap-1"
        onSubmit={(e) => {
          e.preventDefault();
          applySpan();
        }}
      >
        <label className="text-xs text-muted" htmlFor="range-span">
          Last …
        </label>
        <div className="flex gap-1">
          <input
            id="range-span"
            className={field}
            placeholder="90m, 3h, 2d"
            value={span}
            aria-invalid={spanError !== null}
            aria-describedby={spanError ? 'range-span-error' : undefined}
            onChange={(e) => {
              setSpan(e.target.value);
              setSpanError(null);
            }}
          />
          <button type="submit" className="rounded border border-line px-2">
            Apply
          </button>
        </div>
        {spanError ? (
          <span id="range-span-error" role="alert" className="text-xs text-red-700 dark:text-red-300">
            {spanError}
          </span>
        ) : null}
      </form>

      <form
        className="flex flex-col gap-1"
        onSubmit={(e) => {
          e.preventDefault();
          applyAbsolute();
        }}
      >
        <span className="text-xs text-muted">
          From and to ({INSTANT_HINT}, {zone === 'utc' ? 'UTC' : 'local time'}; the end is not included)
        </span>
        <div className="flex items-center gap-1">
          <input
            aria-label={`From (${fromLabel})`}
            className={field}
            value={from}
            onChange={(e) => {
              setFrom(e.target.value);
              setAbsError(null);
            }}
          />
          <span className="shrink-0 text-xs text-muted">{fromLabel}</span>
        </div>
        <div className="flex items-center gap-1">
          <input
            aria-label={`To (${toLabel})`}
            className={field}
            value={to}
            onChange={(e) => {
              setTo(e.target.value);
              setAbsError(null);
            }}
          />
          <span className="shrink-0 text-xs text-muted">{toLabel}</span>
        </div>
        <div className="flex items-center gap-2">
          <button type="submit" className="rounded border border-line px-2">
            Apply
          </button>
          {absError ? (
            <span role="alert" className="text-xs text-red-700 dark:text-red-300">
              {absError}
            </span>
          ) : null}
        </div>
      </form>
    </div>
  );
}
