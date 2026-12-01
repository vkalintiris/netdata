// The time part of the bar (design 3.1): the range, the zone of display, "go to time" and refresh.
// Its width does not change with its state, so that nothing below it moves: the range shows in a box of
// fixed width (cut, with the whole text on hover), and Refresh stays in place, disabled for an absolute range.

import { useState } from 'react';
import type { Zone } from '../../lib/time';
import { PRESETS, parseSpan, type Range } from '../../state/address';
import { openListAt, setRangeAsHistoryStep, widenRangeAsHistoryStep } from '../../state/actions';
import { addressStore, useAddressState, useOwnParams } from '../../state/store';
import { Popover, PopoverContent, PopoverTrigger } from '../../components/ui/Popover';
import { zoneLabel } from '../../lib/time';
import { GoToPanel, type GoTo } from './GoToPanel';
import { humanSpan, rangeLabel, windowWords } from './parse';
import { RangePanel } from './RangePanel';

const button = 'rounded border border-line px-2 py-0.5 whitespace-nowrap';

/** A wider range as the shared actions write it: a relative span, or an absolute range keeping its end. */
function applyWidened(current: Range, next: Range): void {
  if (next === current) return addressStore().refresh();
  if (next.kind === 'relative') return widenRangeAsHistoryStep(next.seconds);
  if (current.kind === 'absolute' && next.before === current.before) return widenRangeAsHistoryStep(next.before - next.after);
  setRangeAsHistoryStep(next);
}

export function TimeBar() {
  const { window: w } = useAddressState();
  const [time, setTime] = useOwnParams('time');
  const [rangeOpen, setRangeOpen] = useState(false);
  const [gotoOpen, setGotoOpen] = useState(false);
  const zone = time.zone;
  const label = rangeLabel(time.range, zone);
  const full = time.range.kind === 'relative' ? `${label}: ${windowWords(w.after, w.before, zone)}` : label;

  const pick = (r: Range) => {
    setRangeAsHistoryStep(r);
    setRangeOpen(false);
  };
  const go: GoTo = {
    open: (anchor) => {
      openListAt(anchor);
      setGotoOpen(false);
    },
    widen: (r, anchor) => {
      applyWidened(time.range, r);
      openListAt(anchor);
      setGotoOpen(false);
    },
  };

  return (
    <div className="flex min-w-0 items-center gap-1.5" data-testid="time-bar">
      {/* One click away where the bar has room; behind the range button elsewhere. */}
      <div className="hidden overflow-hidden rounded border border-line xl:flex" role="group" aria-label="Presets" data-testid="inline-presets">
        {PRESETS.map((p) => {
          const seconds = parseSpan(p)!;
          const on = time.range.kind === 'relative' && time.range.seconds === seconds;
          return (
            <button
              key={p}
              type="button"
              aria-pressed={on}
              aria-label={`Last ${humanSpan(seconds)}`}
              title={`Last ${humanSpan(seconds)}`}
              className={`px-1.5 py-0.5 ${on ? 'bg-accent text-accent-fg' : ''}`}
              onClick={() => pick({ kind: 'relative', seconds })}
            >
              {p}
            </button>
          );
        })}
      </div>

      <Popover open={rangeOpen} onOpenChange={setRangeOpen}>
        <PopoverTrigger asChild>
          <button
            type="button"
            className={`${button} flex w-[15rem] items-center gap-1 text-left lg:w-[26rem]`}
            data-testid="range-button"
            title={full}
            aria-label={`Range: ${full}. Change the range`}
          >
            <span className="min-w-0 flex-1 truncate">
              {label}
              {time.range.kind === 'relative' ? (
                <span className="ml-1.5 text-xs text-muted tabular-nums" data-testid="window">
                  {windowWords(w.after, w.before, zone)}
                </span>
              ) : null}
            </span>
            <span aria-hidden>▾</span>
          </button>
        </PopoverTrigger>
        <PopoverContent label="Range">
          <RangePanel range={time.range} window={w} zone={zone} onPick={pick} />
        </PopoverContent>
      </Popover>

      <div className="flex overflow-hidden rounded border border-line" role="group" aria-label="Zone of display">
        {(['local', 'utc'] as Zone[]).map((z) => (
          <button
            key={z}
            type="button"
            aria-pressed={zone === z}
            title={zoneLabel(z, w.before * 1000)}
            className={`px-1.5 py-0.5 ${zone === z ? 'bg-accent text-accent-fg' : ''}`}
            onClick={() => setTime({ zone: z })}
          >
            {z === 'utc' ? 'UTC' : 'Local'}
          </button>
        ))}
      </div>

      <Popover open={gotoOpen} onOpenChange={setGotoOpen}>
        <PopoverTrigger asChild>
          <button type="button" className={button}>
            Go to time
          </button>
        </PopoverTrigger>
        <PopoverContent label="Go to time">
          <GoToPanel range={time.range} window={w} zone={zone} nowMs={addressStore().now()} go={go} />
        </PopoverContent>
      </Popover>

      <button
        type="button"
        className={`${button} disabled:opacity-50`}
        disabled={time.range.kind !== 'relative'}
        title={time.range.kind === 'relative' ? 'Ask again, up to now' : 'An absolute range does not move'}
        onClick={() => addressStore().refresh()}
      >
        Refresh
      </button>
    </div>
  );
}
