// The time part of the bar (design 3.1): the range, the zone of display, "go to time" and refresh.
// Everything folds behind two buttons so that the bar stays one line on a narrow window.

import { useState } from 'react';
import { formatSeconds, zoneLabel, type Zone } from '../../lib/time';
import type { Range } from '../../state/address';
import { addressStore, useAddressState, useOwnParams } from '../../state/store';
import { Popover, PopoverContent, PopoverTrigger } from '../../components/ui/Popover';
import { GoToPanel, type GoTo } from './GoToPanel';
import { openListAt } from './listAnchor';
import { rangeLabel } from './parse';
import { RangePanel } from './RangePanel';

const button = 'rounded border border-line px-2 py-0.5 whitespace-nowrap';

/** The page's clock: the fake plugin's frozen one when set, as the address store resolves ranges. */
function nowOf(fakenow: string): number {
  const frozen = Number(fakenow);
  return fakenow !== '' && Number.isFinite(frozen) && frozen > 0 ? frozen : Date.now();
}

export function TimeBar() {
  const { address, window: w } = useAddressState();
  const [time, setTime] = useOwnParams('time');
  const [rangeOpen, setRangeOpen] = useState(false);
  const [gotoOpen, setGotoOpen] = useState(false);
  const zone = time.zone;
  const label = zoneLabel(zone, w.before * 1000);

  const pick = (r: Range) => {
    setTime({ range: r });
    setRangeOpen(false);
  };
  const go: GoTo = {
    open: (anchor) => {
      openListAt(anchor);
      setGotoOpen(false);
    },
    widen: (r, anchor) => {
      // An unchanged relative range only needs to be resolved again to reach a newer instant.
      if (r === time.range) addressStore().refresh();
      else setTime({ range: r });
      openListAt(anchor);
      setGotoOpen(false);
    },
  };

  return (
    <div className="flex min-w-0 flex-wrap items-center gap-1.5" data-testid="time-bar">
      <Popover open={rangeOpen} onOpenChange={setRangeOpen}>
        <PopoverTrigger asChild>
          <button type="button" className={`${button} min-w-0 max-w-full truncate`} data-testid="range-button" aria-label={`Range: ${rangeLabel(time.range, zone)} ${label}. Change the range`}>
            {rangeLabel(time.range, zone)}
            {time.range.kind === 'absolute' ? <span className="ml-1 text-xs text-muted">{label}</span> : null} <span aria-hidden>▾</span>
          </button>
        </PopoverTrigger>
        <PopoverContent label="Range">
          <RangePanel range={time.range} window={w} zone={zone} onPick={pick} />
        </PopoverContent>
      </Popover>

      {time.range.kind === 'relative' ? (
        <span className="hidden text-xs text-muted tabular-nums lg:inline" data-testid="window">
          {formatSeconds(w.after, zone)} to {formatSeconds(w.before, zone)} {label}
        </span>
      ) : null}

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
          <GoToPanel range={time.range} window={w} zone={zone} nowMs={nowOf(address.fakenow)} go={go} />
        </PopoverContent>
      </Popover>

      {time.range.kind === 'relative' ? (
        <button type="button" className={button} title="Ask again, up to now" onClick={() => addressStore().refresh()}>
          Refresh
        </button>
      ) : null}
    </div>
  );
}
