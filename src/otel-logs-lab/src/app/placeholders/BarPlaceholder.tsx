// The bar's placeholder: presets, the zone and "copy link", to exercise the address. The time feature
// replaces it (inventory U01 to U04, U30).

import { useState } from 'react';
import { PRESETS, parseSpan } from '../../state/address';
import { addressStore, useAddressState, useOwnParams } from '../../state/store';
import { formatSeconds, zoneLabel } from '../../lib/time';

export function BarPlaceholder() {
  const { window: w, resolvedAt } = useAddressState();
  const [time, setTime] = useOwnParams('time');
  const [link, setLink] = useState('');
  return (
    <>
      <span className="font-semibold">Logs</span>
      {PRESETS.map((p) => (
        <button
          key={p}
          type="button"
          className={`rounded border px-1.5 ${time.range.kind === 'relative' && time.range.seconds === parseSpan(p) ? 'border-accent' : 'border-line'}`}
          onClick={() => setTime({ range: { kind: 'relative', seconds: parseSpan(p)! } })}
        >
          {p}
        </button>
      ))}
      <select className="rounded border border-line bg-panel px-1" value={time.zone} onChange={(e) => setTime({ zone: e.target.value as 'local' | 'utc' })} aria-label="Zone of display">
        <option value="local">local</option>
        <option value="utc">UTC</option>
      </select>
      <span className="text-xs text-muted" data-testid="window">
        {formatSeconds(w.after, time.zone)} to {formatSeconds(w.before, time.zone)} {zoneLabel(time.zone, resolvedAt)}
      </span>
      <button
        type="button"
        className="rounded border border-line px-1.5"
        onClick={() => {
          const url = `${location.origin}${location.pathname}${addressStore().link()}`;
          setLink(url);
          void navigator.clipboard?.writeText(url).catch(() => {});
        }}
      >
        Copy link
      </button>
      {link ? (
        <input readOnly className="w-64 rounded border border-line bg-panel px-1 text-xs" value={link} data-testid="link" aria-label="Link" />
      ) : null}
    </>
  );
}
