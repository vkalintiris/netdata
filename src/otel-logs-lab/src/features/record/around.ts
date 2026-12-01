// "Around this record" (design 3.6), free of React: the source of the lines (pod, container, instance, host,
// service, in that fixed order from narrow to wide), the two questions either side of the record, the
// address value of the view, and the line that says what the view shows.

import { nanosToSeconds, parseNanos, type Condition, type Resource, type Row, type RowsRequest } from '../../api/wire';
import { formatNanos, zoneLabel, type Zone } from '../../lib/time';

/** The `lv` name of the view over the list. */
export const AROUND_VIEW = 'around';

/** The resource keys that name a source, in the order the design fixes. */
export const SOURCE_KEYS = ['k8s.pod.name', 'container.id', 'service.instance.id', 'host.name'] as const;
export type SourceKey = (typeof SOURCE_KEYS)[number] | 'service';

const SOURCE_NOUN: Record<SourceKey, string> = {
  'k8s.pod.name': 'pod',
  'container.id': 'container',
  'service.instance.id': 'instance',
  'host.name': 'host',
  service: 'service',
};

export interface Source {
  key: SourceKey;
  /** The source's own value; for `service`, the service name (`null`: records without one). */
  value: string | null;
  service: string | null;
  /** "pod checkout-7f9", "service checkout", "no service name". */
  label: string;
  where: Condition[];
}

function first(resource: Resource, key: string): string | null {
  for (const [k, v] of resource) if (k === key) return v;
  return null;
}

/**
 * Every source the record has, in the fixed order, each together with the service, and last the service
 * alone. The first is the default; the ones after it are wider, the ones before it narrower.
 */
export function sourcesOf(resource: Resource): Source[] {
  const service = first(resource, 'service.name');
  // "No service name" is a stream of its own, so it is matched as the field being absent.
  const serviceCond: Condition = { key: 'resource.attributes.service.name', op: 'in', values: [service] };
  const out: Source[] = [];
  for (const key of SOURCE_KEYS) {
    const value = first(resource, key);
    if (value === null) continue;
    out.push({ key, value, service, label: `${SOURCE_NOUN[key]} ${value}`, where: [serviceCond, { key: `resource.attributes.${key}`, op: 'in', values: [value] }] });
  }
  out.push({ key: 'service', value: service, service, label: service === null ? 'no service name' : `service ${service}`, where: [serviceCond] });
  return out;
}

/** The source the address names, or the default when it names none this record has. */
export function pickSource(sources: readonly Source[], wanted: string | null): Source {
  return sources.find((s) => s.key === wanted) ?? sources[0]!;
}

export const DAY = 86_400;

/**
 * The two questions of the view: older lines (backward from the record) and newer lines (forward), each in
 * its own window of `days` days on its side of the record, whatever the page's range and query.
 */
export function aroundRequests(row: Row, where: Condition[], days: { older: number; newer: number }, limit: number): { older: RowsRequest; newer: RowsRequest } {
  const s = nanosToSeconds(parseNanos(row.t));
  return {
    older: { op: 'rows', query: { after: s - DAY * days.older, before: s + 1, where }, limit, direction: 'backward', anchor: { id: row.id } },
    newer: { op: 'rows', query: { after: s, before: s + DAY * days.newer + 1, where }, limit, direction: 'forward', anchor: { id: row.id } },
  };
}

/** What `around` holds: the source and the record the view is around (the centre). */
export interface AroundParam {
  /** `null`: the default source of the centre record. */
  source: string | null;
  centre: string;
}

/**
 * `around` is `<source key>:<record id>`. The source keys hold no `:`, so the id (which may) is the rest.
 * A value without `:` is the older form, a source alone, around the open record.
 */
export function parseAround(value: string | null, rec: string | null): AroundParam | null {
  if (value === null) return rec === null ? null : { source: null, centre: rec };
  const i = value.indexOf(':');
  if (i < 0) return rec === null ? null : { source: value, centre: rec };
  const centre = value.slice(i + 1);
  if (centre === '') return rec === null ? null : { source: value.slice(0, i), centre: rec };
  return { source: value.slice(0, i), centre };
}

export function aroundValue(source: string, centre: string): string {
  return `${source}:${centre}`;
}

/** "Lines of pod checkout-7f9 around 14:02:07 UTC+02:00, whatever the filters". */
export function aroundTitle(source: Source, row: Row, zone: Zone): string {
  const ns = parseNanos(row.t);
  const at = `${formatNanos(ns, zone, { precision: 's' })} ${zoneLabel(zone, Number(ns / 1_000_000n))}`;
  const of = source.key === 'service' && source.value === null ? 'Lines without a service name' : `Lines of ${source.label}`;
  return `${of} around ${at}, whatever the filters`;
}

/** The source one step narrower or wider in the fixed order, or `null` at that end. */
export function stepSource(sources: readonly Source[], current: Source, step: -1 | 1): Source | null {
  const i = sources.findIndex((s) => s.key === current.key);
  return sources[i + step] ?? null;
}
