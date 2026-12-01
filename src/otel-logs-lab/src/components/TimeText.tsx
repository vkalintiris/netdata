// A time with its zone always visible; the full value with nanoseconds on hover.

import { nanosToMillis } from '../api/wire';
import { formatNanos, zoneLabel, type FormatOptions, type Zone } from '../lib/time';

export function TimeText({ ns, zone, showZone = true, ...opts }: { ns: bigint; zone: Zone; showZone?: boolean } & FormatOptions) {
  const ms = nanosToMillis(ns);
  const label = zoneLabel(zone, ms);
  return (
    <time dateTime={new Date(ms).toISOString()} title={`${formatNanos(ns, zone, { precision: 'ns' })} ${label}`} className="tabular-nums">
      {formatNanos(ns, zone, opts)}
      {showZone ? <span className="ml-1 text-xs text-muted">{label}</span> : null}
    </time>
  );
}
