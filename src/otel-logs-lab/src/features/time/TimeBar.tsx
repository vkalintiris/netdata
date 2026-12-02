// The time part of the bar (design 3.1): the range, the zone of display, "go to time" and refresh.
// Its width does not change with its state, so that nothing below it moves: the range shows in a box of
// fixed width (cut, with the whole text on hover only when cut), and Refresh stays in place, disabled for
// an absolute range.

import { useState } from 'react';
import type { Zone } from '../../lib/time';
import { PRESETS, parseSpan, type Range } from '../../state/address';
import { goToTimeAsHistoryStep, openListAt, setRangeAsHistoryStep } from '../../state/actions';
import { useNarrow } from '../../state/frame';
import { addressStore, useAddressParams, useAddressState, useOwnParams } from '../../state/store';
import { Popover, PopoverContent, PopoverTrigger } from '../../components/ui/Popover';
import { Truncate } from '../../components/Truncate';
import { zoneLabel } from '../../lib/time';
import { GoToPanel, type GoTo } from './GoToPanel';
import { humanSpan, rangeLabel, windowWords } from './parse';
import { RangePanel } from './RangePanel';

const button = 'rounded border border-line px-2 py-0.5 whitespace-nowrap';

export function TimeBar() {
  const { window: w } = useAddressState();
  const [time, setTime] = useOwnParams('time');
  const [rangeOpen, setRangeOpen] = useState(false);
  const [gotoOpen, setGotoOpen] = useState(false);
  const zone = time.zone;
  const label = rangeLabel(time.range, zone);
  // While live the window moves with every update: the box names the range ("Last 1 hour"), not frozen times.
  const { paused, order } = useAddressParams('paused', 'order');
  const following = time.range.kind === 'relative' && !paused && order === 'newest';
  const full = time.range.kind !== 'relative' ? label : following ? `${label}, following live` : `${label}: ${windowWords(w.after, w.before, zone)}`;
  // On narrow windows the time area has about 290 px: the box shows the range's name only, and "Go to time"
  // and Refresh are short, so that all four stay in view.
  const narrow = useNarrow();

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
      goToTimeAsHistoryStep(r, anchor);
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
            className={`${button} flex items-center gap-1 text-left ${narrow ? 'w-[8rem]' : 'w-[15rem] lg:w-[26rem]'}`}
            data-testid="range-button"
            title={narrow && full !== label ? full : undefined}
            aria-label={`Range: ${full}. Change the range`}
          >
            <Truncate text={narrow ? label : full} inControl className="flex-1">
              {label}
              {time.range.kind === 'relative' && !narrow && !following ? (
                <span className="ml-1.5 text-xs text-muted tabular-nums" data-testid="window">
                  {windowWords(w.after, w.before, zone)}
                </span>
              ) : null}
            </Truncate>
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
          <button type="button" className={button} aria-label="Go to time" title={narrow ? 'Go to time' : undefined}>
            {narrow ? 'Go to' : 'Go to time'}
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
        aria-label="Refresh"
        title={time.range.kind === 'relative' ? 'Ask again, up to now' : 'An absolute range does not move'}
        onClick={() => addressStore().refresh()}
      >
        {narrow ? <span aria-hidden>↻</span> : 'Refresh'}
      </button>
    </div>
  );
}
