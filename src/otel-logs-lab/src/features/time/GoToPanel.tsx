// "Go to time" (design 3.1): an instant inside the range opens the list there; one outside is refused
// with the offer to widen the range.

import { useState } from 'react';
import type { Window } from '../../api/wire';
import { formatNanos, zoneLabel, type Zone } from '../../lib/time';
import type { Range } from '../../state/address';
import { anchorOf, INSTANT_HINT, parseInstant, placeOf, widenedRange } from './parse';

export interface GoTo {
  /** Opens the list at the anchor. */
  open(anchor: string): void;
  /** Sets a wider range, then opens the list at the anchor. */
  widen(range: Range, anchor: string): void;
}

type Refusal = { ns: bigint; place: 'before' | 'after'; widened: Range | null };

export function GoToPanel({ range, window: w, zone, nowMs, go }: { range: Range; window: Window; zone: Zone; nowMs: number; go: GoTo }) {
  const [text, setText] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [refusal, setRefusal] = useState<Refusal | null>(null);
  const label = zoneLabel(zone, w.before * 1000);

  const submit = () => {
    const p = parseInstant(text, zone);
    if (!p.ok) return setError(p.error);
    const place = placeOf(w, p.value);
    if (place === 'inside') return go.open(anchorOf(p.value));
    setRefusal({ ns: p.value, place, widened: widenedRange(range, w, p.value, nowMs) });
  };

  return (
    <form
      className="flex w-[min(90vw,22rem)] flex-col gap-1"
      data-testid="goto-panel"
      onSubmit={(e) => {
        e.preventDefault();
        submit();
      }}
    >
      <label htmlFor="goto-time" className="text-xs text-muted">
        Open the list at ({INSTANT_HINT}, {label})
      </label>
      <div className="flex gap-1">
        <input
          id="goto-time"
          className="w-full rounded border border-line bg-bg px-1.5 py-0.5 font-mono text-sm"
          placeholder={INSTANT_HINT}
          value={text}
          aria-invalid={error !== null}
          onChange={(e) => {
            setText(e.target.value);
            setError(null);
            setRefusal(null);
          }}
        />
        <button type="submit" className="rounded border border-line px-2">
          Go
        </button>
      </div>
      {error ? (
        <span role="alert" className="text-xs text-red-700 dark:text-red-300">
          {error}
        </span>
      ) : null}
      {refusal ? (
        <div role="alert" className="flex flex-col items-start gap-1 text-xs" data-testid="goto-refusal">
          <span>
            {formatNanos(refusal.ns, zone, { precision: 's' })} {label} is {refusal.place === 'before' ? 'before the start' : 'after the end'} of the
            range.
          </span>
          {refusal.widened ? (
            <button type="button" className="rounded border border-line px-2 py-0.5" onClick={() => go.widen(refusal.widened!, anchorOf(refusal.ns))}>
              Widen the range to include it
            </button>
          ) : (
            <span className="text-muted">It is in the future; no range can hold it yet.</span>
          )}
        </div>
      ) : null}
    </form>
  );
}
