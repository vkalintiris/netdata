// Generated logs for the fake plugin. A "file" is the records of one service in one hour: a block.
// Every block is generated from (seed, service, hour) alone, so any window can be answered, and the
// truth for any window and filter can be computed by walking the same blocks.

import { levelOf } from '../lib/level';
import type { Level, Pair, Resource, Scope, TimeSource } from '../api/wire';

/** A field of a generated record keeps its OTLP type; the wire carries it as a string. */
export type FakePair = [key: string, value: string | number | boolean];
import { hash, hex, int, mulberry32, pick, type Rng } from './rng';

export type DataName = 'small' | 'default' | 'wide' | 'empty' | 'long' | 'live' | 'old';

export interface DataSpec {
  name: DataName;
  services: number;
  historyHours: number;
  /** Average records per service per hour. */
  ratePerHour: number;
  /** Every service writes records with hundreds of attributes. */
  wide: boolean;
  /** Server time per file read, in ms, reported as `took_ms` (the 20-second rule triggers on long ranges). */
  perFileMs?: number;
  /** One service writes this many records per hour, half of them warnings and errors (live mode). */
  steady?: { service: number; perHour: number };
  /** The history ends this many hours before now: a node that stopped receiving logs long ago. */
  endsHoursAgo?: number;
}

export const DATA_SPECS: Record<DataName, DataSpec> = {
  small: { name: 'small', services: 3, historyHours: 6, ratePerHour: 40, wide: false },
  default: { name: 'default', services: 36, historyHours: 72, ratePerHour: 30, wide: false },
  wide: { name: 'wide', services: 6, historyHours: 24, ratePerHour: 12, wide: true },
  empty: { name: 'empty', services: 0, historyHours: 0, ratePerHour: 0, wide: false },
  long: { name: 'long', services: 6, historyHours: 95 * 24, ratePerHour: 2, wide: false, perFileMs: 2 },
  live: { name: 'live', services: 4, historyHours: 6, ratePerHour: 30, wide: false, steady: { service: 0, perHour: 1800 } },
  old: { name: 'old', services: 3, historyHours: 24, ratePerHour: 40, wide: false, endsHoursAgo: 35 * 24 },
};

export const NS_PER_S = 1_000_000_000n;
export const NS_PER_MS = 1_000_000n;

export interface FakeRecord {
  /** Nanoseconds: the time the row is ordered by. */
  t: bigint;
  tSec: number;
  /** When the record reaches the plugin, in milliseconds; it is invisible before. */
  arrivalMs: number;
  svc: number;
  hour: number;
  /** Rank among the records of the same instant in the block, in arrival order. */
  rank: number;
  id: string;
  /** Index into the dataset's `resources` and `scopes`. */
  resource: number;
  scope: number;
  t_source: TimeSource;
  observed: bigint;
  severity_text?: string;
  severity_number?: number;
  level: Level;
  trace_id?: string;
  span_id?: string;
  event_name?: string;
  body?: string;
  /** `attributes.*` and `body.*` pairs with their full paths. */
  fields: FakePair[];
  /**
   * A record marked for walking the page (its `attributes.lab.case`): `megabyte-body` has a body of about
   * 1.5 MB (`hugeBody`; `body` holds its first line, which the filters match); `unreadable` is in a file
   * that `record` cannot read; `json-body` has a body that is a JSON text (nested objects, a long array, long
   * strings); `formula-values` has attribute values that start with `=`, `+`, `-` and `@`; `cut-record`
   * has the body of `megabyte-body`, and `record` answers it cut, as the plugin answers a record whose answer
   * would pass 8 MiB (R11); `too-large` is a record `record` answers with a `too_large` issue.
   */
  lab?: LabCase;
}

export type LabCase = 'megabyte-body' | 'unreadable' | 'json-body' | 'formula-values' | 'cut-record' | 'too-large';

export interface Block {
  svc: number;
  hour: number;
  /** Sorted by (t, rank). Includes records that have not arrived yet. */
  records: FakeRecord[];
  /** The file cannot be read: `source_failed`. */
  corrupt: boolean;
  /** The file is only in remote storage, which cannot be reached: `remote_unavailable`. */
  remote: boolean;
  bytes: number;
}

interface ServiceDef {
  idx: number;
  name: string | null;
  language: 'java' | 'go' | 'python' | 'node';
  style: 'text' | 'map' | 'wide';
  http: boolean;
  busy: boolean;
  weight: number;
  resources: number[];
  scopes: number[];
}

const SERVICE_NAMES = [
  'checkout', 'cart', 'payment', 'shipping', 'inventory', 'auth', 'search', 'recommendation', 'email',
  'frontend', 'gateway', 'ledger', 'billing', 'notification', 'catalog', 'pricing', 'currency', 'quote',
  'ad', 'review', 'session', 'profile', 'media', 'thumbnail', 'scheduler', 'importer', 'exporter',
  'reporting', 'audit', 'fraud', 'loyalty', 'coupon', 'tax', 'warehouse', 'returns', 'support',
];
const NAMESPACES = ['shop', 'platform', 'data'];
const LANGUAGES = ['java', 'go', 'python', 'node'] as const;

const SCOPE_NAMES: Record<ServiceDef['language'], [string, string][]> = {
  java: [['io.opentelemetry.java', '2.9.0'], ['com.example.service.Handler', '']],
  go: [['go.opentelemetry.io/contrib/bridges/otelslog', '0.9.0']],
  python: [['opentelemetry.sdk._logs', '1.28.0'], ['app.worker', '']],
  node: [['@opentelemetry/winston-transport', '0.7.0']],
};

const SEVERITY_SPELLINGS: Record<string, string[]> = {
  trace: ['TRACE', 'trace', 'verbose'],
  debug: ['DEBUG', 'debug', 'dbg'],
  info: ['INFO', 'info', 'Information', 'notice', 'informational'],
  warn: ['WARN', 'warning', 'Warning'],
  error: ['ERROR', 'error', 'Err'],
  fatal: ['FATAL', 'CRIT', 'critical', 'panic', 'emerg', 'alert'],
};

const NUMBER_BASE: Record<string, number> = { trace: 1, debug: 5, info: 9, warn: 13, error: 17, fatal: 21 };

const MESSAGES: Record<string, string[]> = {
  trace: ['entering {fn}', 'leaving {fn} after {ms}µs'],
  debug: ['cache lookup for {key}', 'resolved {host} to 10.0.{n}.{m}', 'config reloaded'],
  info: [
    'GET {route} {status} in {ms}ms',
    'user {user} logged in',
    'processed batch of {n} items',
    'cache hit ratio 0.{n}',
    'order {order} placed by {user}',
  ],
  warn: ['slow query took {ms}ms', 'retrying request to {host} (attempt {n})', 'queue depth {n} above 100'],
  error: ['payment failed: timeout', 'connection refused to {host}:5432', 'unhandled exception in {fn}', 'GET {route} 500 in {ms}ms'],
  fatal: ['out of memory: killing worker {n}', 'cannot open database: {host} unreachable'],
};

const ROUTES = ['/api/cart', '/api/pay', '/api/items/{id}', '/health', '/api/search', '/api/users/{id}', '/login'];
const FUNCTIONS = ['handleRequest', 'chargeCard', 'loadCart', 'renderPage', 'syncInventory', 'sendMail'];
const EVENTS = ['http.server.request', 'db.query', 'session.start', 'cache.miss'];
const BUSY_SERVICES = [9, 10];

/** One record in this many is late beyond a few seconds; one in `VERY_LATE` beyond the live margin. */
const LATE = 30;
const VERY_LATE = 200;

export class Dataset {
  readonly services: ServiceDef[] = [];
  readonly resources: Resource[] = [];
  readonly scopes: Scope[] = [];
  private blocks = new Map<string, Block>();

  constructor(
    readonly spec: DataSpec,
    readonly seed: number,
  ) {
    const rng = mulberry32(hash(seed, 1));
    for (let i = 0; i < spec.services; i++) this.services.push(this.makeService(i, rng));
  }

  /** The hours that hold data at `nowMs`: the history slides with time, like retention. */
  hours(nowMs: number): { first: number; last: number } {
    const last = Math.floor(nowMs / 3_600_000) - (this.spec.endsHoursAgo ?? 0);
    return { first: last - this.spec.historyHours + 1, last };
  }

  block(svc: number, hour: number): Block {
    const k = `${svc}:${hour}`;
    let b = this.blocks.get(k);
    if (!b) {
      b = this.makeBlock(svc, hour);
      if (this.blocks.size > 20_000) this.blocks.clear();
      this.blocks.set(k, b);
    }
    return b;
  }

  private makeService(idx: number, rng: Rng): ServiceDef {
    // One stream sends no service name: "no name" is a stream too.
    const name = idx === 7 % this.spec.services && this.spec.services > 3 ? null : SERVICE_NAMES[idx % SERVICE_NAMES.length]! + (idx >= SERVICE_NAMES.length ? `-${idx}` : '');
    const language = LANGUAGES[idx % LANGUAGES.length]!;
    const style: ServiceDef['style'] = this.spec.wide || idx === 5 ? 'wide' : idx % 3 === 2 ? 'map' : 'text';
    const namespace = idx % 5 === 4 ? null : NAMESPACES[idx % NAMESPACES.length]!;
    const k8s = idx % 6 !== 3;
    const instances = 1 + (idx % 3);
    const resources: number[] = [];
    for (let i = 0; i < instances; i++) {
      const host = `n${String(1 + ((idx * 3 + i) % 12)).padStart(2, '0')}`;
      const pod = `${name ?? 'unknown'}-${hex(rng, 5)}-${hex(rng, 5)}`;
      const r: Pair[] = [];
      if (name) r.push(['service.name', name]);
      if (namespace) r.push(['service.namespace', namespace]);
      r.push(['service.version', `1.${idx % 7}.${i}`]);
      r.push(['service.instance.id', `${hex(rng, 8)}-${hex(rng, 4)}`]);
      r.push(['host.name', host]);
      if (k8s) {
        r.push(['k8s.namespace.name', namespace ?? 'default']);
        r.push(['k8s.pod.name', pod]);
        r.push(['k8s.container.name', name ?? 'app']);
        r.push(['container.id', hex(rng, 64)]);
      }
      r.push(['deployment.environment.name', idx % 9 === 8 ? 'staging' : 'production']);
      r.push(['telemetry.sdk.language', language]);
      r.push(['telemetry.sdk.name', 'opentelemetry']);
      r.push(['cloud.region', pick(rng, ['eu-west-1', 'us-east-1', 'ap-south-1'])]);
      resources.push(this.resources.push(r) - 1);
    }
    const scopes = SCOPE_NAMES[language].map(([n, v], i) =>
      this.scopes.push({ name: n, version: v, attributes: i === 0 && language === 'java' ? [['logger.kind', 'slf4j']] : [] }) - 1,
    );
    // Two busy services write enough per file for some fields to have "many" values there.
    const busy = BUSY_SERVICES.includes(idx);
    return { idx, name, language, style, http: idx % 4 !== 3, busy, weight: busy ? 12 + rng() * 2 : 0.3 + rng() * 2.5, resources, scopes };
  }

  private makeBlock(svc: number, hour: number): Block {
    const s = this.services[svc]!;
    const rng = mulberry32(hash(this.seed, svc, hour));
    const hourOfDay = ((hour % 24) + 24) % 24;
    const diurnal = 0.6 + 0.4 * Math.sin((2 * Math.PI * hourOfDay) / 24);
    const steady = this.spec.steady?.service === svc ? this.spec.steady.perHour : null;
    const n = steady ?? Math.max(0, Math.round(this.spec.ratePerHour * s.weight * diurnal * (0.6 + 0.8 * rng())));
    const hourNs = BigInt(hour) * 3600n * NS_PER_S;
    const times: bigint[] = [];
    for (let i = 0; i < n; i++) {
      const prev = times[times.length - 1];
      const r = rng();
      // Some records share an instant; some share a millisecond only.
      if (prev !== undefined && r < 0.05) times.push(prev);
      else if (prev !== undefined && r < 0.1) times.push(prev - (prev % NS_PER_MS) + BigInt(int(rng, 0, 999_999)));
      // A steady service writes evenly, so that live mode sees its records every few seconds.
      else if (steady !== null) times.push(hourNs + BigInt(Math.floor(((i + rng()) * 3_600_000) / n)) * NS_PER_MS);
      else times.push(hourNs + BigInt(Math.floor(rng() * 3_600_000)) * NS_PER_MS + BigInt(int(rng, 0, 999_999)));
    }
    times.sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    const traces = Array.from({ length: Math.max(1, Math.floor(n / 6)) }, () => hex(rng, 32));
    const records: FakeRecord[] = [];
    let bytes = 0;
    for (let i = 0; i < times.length; i++) {
      const t = times[i]!;
      const prev = records[records.length - 1];
      const rank = prev && prev.t === t ? prev.rank + 1 : 0;
      const rec = this.makeRecord(s, hour, t, rank, rng, traces, steady !== null);
      // From hashes, not from `rng`: the records drawn before these fields existed stay the same.
      this.mark(rec, i);
      bytes += 120 + rec.fields.length * 40 + (rec.body?.length ?? 0);
      records.push(rec);
    }
    const h = hash(this.seed, svc, hour, 99);
    return {
      svc,
      hour,
      records,
      corrupt: records.length > 0 && h % 300 === 0,
      remote: records.length > 0 && h % 300 === 1,
      bytes,
    };
  }

  /**
   * Fields for completion and the record panel: long URLs (over 256 bytes, many sharing their first 256),
   * city names with upper-case and non-ASCII letters, and the walk's marked records (the first four records
   * of each hour of the first service).
   */
  private mark(rec: FakeRecord, i: number): void {
    const h = hash(this.seed, rec.svc, rec.hour, i, 7);
    const route = rec.fields.find(([k]) => k === 'attributes.http.route')?.[1];
    if (typeof route === 'string' && h % 10 === 0) {
      const page = 1 + (h % 97);
      rec.fields.push(['attributes.url.full', `https://shop.example.com${route}?tracking=${'t'.repeat(240)}&page=${page}`]);
    } else if (typeof route === 'string' && h % 10 === 1) rec.fields.push(['attributes.url.full', `https://shop.example.com${route}?page=${1 + (h % 9)}`]);
    if (h % 7 === 0) rec.fields.push(['attributes.geo.city', CITIES[(h >>> 8) % CITIES.length]!]);
    if (rec.svc === 0 && i < LAB_CASES.length) {
      rec.lab = LAB_CASES[i]!;
      rec.fields.push(['attributes.lab.case', rec.lab]);
      if (rec.lab === 'megabyte-body' || rec.lab === 'cut-record') rec.body = HUGE_FIRST_LINE;
      if (rec.lab === 'json-body') rec.body = jsonBody(h);
      // Values a spreadsheet would read as formulas (the download's CSV rule).
      if (rec.lab === 'formula-values')
        rec.fields.push(
          ['attributes.sheet.formula', `=HYPERLINK("https://example.com/${h % 1000}","open")`],
          ['attributes.phone', `+1 555 01${String(h % 100).padStart(2, '0')}`],
          ['attributes.balance.delta', `-${(h % 10000) / 100}`],
          ['attributes.mention', `@oncall-${h % 7}`],
        );
    }
  }

  private makeRecord(s: ServiceDef, hour: number, t: bigint, rank: number, rng: Rng, traces: string[], steady = false): FakeRecord {
    const tSec = Number(t / NS_PER_S);
    const tMs = Number(t / NS_PER_MS);
    const lateRoll = rng();
    const delayMs =
      lateRoll < 1 / VERY_LATE ? int(rng, 70_000, 600_000) : lateRoll < 1 / LATE ? int(rng, 2_000, 55_000) : int(rng, 0, 1_500);
    const srcRoll = rng();
    // As the plugin tells them: `observed` when the time is the observed time; a record stamped by the
    // clock (no time, no observed time) has its observed time unset (0) and reads `record`.
    const t_source: TimeSource = srcRoll < 0.93 || srcRoll >= 0.99 ? 'record' : 'observed';
    // The delay is drawn for every record, so that the data that follows stays the same for a seed.
    const delay = BigInt(int(rng, 0, 900)) * NS_PER_MS;
    const observed = srcRoll >= 0.99 ? 0n : t_source === 'observed' ? t : t + delay;

    // A steady service: half of its records are warnings and errors.
    const lroll = steady ? 0.5 + rng() * 0.48 : rng();
    const lvl =
      lroll < 0.03 ? 'trace' : lroll < 0.15 ? 'debug' : lroll < 0.74 ? 'info' : lroll < 0.87 ? 'warn' : lroll < 0.98 ? 'error' : lroll < 0.99 ? 'fatal' : lroll < 0.995 ? 'unknown' : 'none';
    let severity_text: string | undefined;
    let severity_number: number | undefined;
    if (lvl === 'unknown') {
      if (rng() < 0.5) severity_text = 'SEVERE';
      else severity_number = 30;
    } else if (lvl !== 'none') {
      const form = rng();
      const num = NUMBER_BASE[lvl]! + int(rng, 0, 3);
      if (form < 0.3) severity_number = num;
      else if (form < 0.6) severity_text = pick(rng, SEVERITY_SPELLINGS[lvl]!);
      else {
        severity_number = num;
        severity_text = SEVERITY_SPELLINGS[lvl]![0];
      }
    }
    const level = levelOf(severity_number, severity_text);

    const vars = {
      fn: pick(rng, FUNCTIONS),
      ms: String(int(rng, 1, 4000)),
      key: `k${int(rng, 1, 500)}`,
      host: `db-${int(rng, 1, 4)}.internal`,
      n: String(int(rng, 1, 99)),
      m: String(int(rng, 1, 254)),
      route: pick(rng, ROUTES).replace('{id}', String(int(rng, 1, 9999))),
      status: pick(rng, ['200', '200', '200', '201', '204', '404']),
      user: `u-${int(rng, 100000, 999999)}`,
      order: `o-${hex(rng, 10)}`,
    };
    const fill = (tpl: string) => tpl.replace(/\{(\w+)\}/g, (_, k: string) => vars[k as keyof typeof vars] ?? k);
    const msgLevel = lvl === 'unknown' || lvl === 'none' ? 'info' : lvl;

    const fields: FakePair[] = [];
    let body: string | undefined;
    const isError = level === 'error' || level === 'fatal';
    if (s.style === 'map') {
      // Half of the map services name their message leaf `msg` (the row's message); the others do not, so
      // their rows show pairs, as a map body without such a leaf does on the plugin.
      fields.push([s.idx % 6 === 2 ? 'body.msg' : 'body.summary', fill(pick(rng, MESSAGES[msgLevel]!))]);
      fields.push(['body.user.name', pick(rng, ['ana', 'bo', 'chen', 'dara', 'eli', 'fay', 'gus', 'hana'])]);
      fields.push(['body.user.id', vars.user]);
      fields.push(['body.request.method', pick(rng, ['GET', 'POST', 'PUT', 'DELETE'])]);
      fields.push(['body.request.path', vars.route]);
      fields.push(['body.latency_ms', int(rng, 1, 5000)]);
      fields.push(['body.ok', !isError]);
      // A field with several values arrives as several pairs.
      const tags = ['beta', 'mobile', 'eu', 'retry', 'canary'].filter(() => rng() < 0.3);
      for (const tag of tags) fields.push(['body.tags', tag]);
    } else {
      body = fill(pick(rng, MESSAGES[msgLevel]!));
      // Very long values: a stack trace in the body.
      if (isError && rng() < 0.05) body += '\n' + stackTrace(rng, int(rng, 400, 900));
    }

    fields.push(['attributes.code.function', vars.fn]);
    fields.push(['attributes.thread.name', `worker-${int(rng, 1, 16)}`]);
    if (s.http && rng() < 0.7) {
      fields.push(['attributes.http.route', vars.route.replace(/\d+/g, '{id}')]);
      fields.push(['attributes.http.request.method', pick(rng, ['GET', 'GET', 'POST', 'PUT'])]);
      fields.push(['attributes.http.response.status_code', isError ? pick(rng, [500, 502, 503]) : pick(rng, [200, 200, 201, 204, 404])]);
    }
    // Many values in the busy services' files, few elsewhere: counted in some files, not in others.
    if (rng() < 0.4) fields.push(['attributes.user.id', vars.user]);
    // Only in the busy services and unique: never countable.
    if (s.busy) fields.push(['attributes.request.id', hex(rng, 16)]);
    // Few values per file but different ones every hour: more than 1,000 over a long range.
    fields.push(['attributes.session.bucket', `s-${hour}-${int(rng, 1, 60)}`]);
    if (isError) {
      fields.push(['attributes.error.type', pick(rng, ['timeout', 'connection_refused', 'NullPointerException', 'OOM'])]);
      if (rng() < 0.1) fields.push(['attributes.exception.stacktrace', stackTrace(rng, int(rng, 500, 1200))]);
    }
    // The wide data has a field with more values than one `stats` call lists by (200): few per file (never
    // "many"), different per service and hour, so that every call of a day's timeline shows `unlisted`.
    if (this.spec.wide) fields.push(['attributes.shard', `shard-${hour}-${s.idx}-${int(rng, 1, 12)}`]);
    // In the default data only some of the wide service's records are wide, to keep memory modest.
    if (s.style === 'wide' && (this.spec.wide || rng() < 0.2)) {
      const count = int(rng, 250, 400);
      for (let i = 0; i < count; i++) {
        if (i % 5 === 0) fields.push([`attributes.feature.flag.f${String(i).padStart(3, '0')}`, rng() < 0.5]);
        else fields.push([`attributes.app.config.k${String(i).padStart(3, '0')}`, `v${int(rng, 1, 6)}`]);
      }
    }

    const traced = s.http && rng() < 0.6;
    const rec: FakeRecord = {
      t,
      tSec,
      arrivalMs: tMs + delayMs,
      svc: s.idx,
      hour,
      rank,
      id: `${t}.${s.idx}.${rank}`,
      resource: pick(rng, s.resources),
      scope: pick(rng, s.scopes),
      t_source,
      observed,
      level,
      fields,
    };
    if (severity_text !== undefined) rec.severity_text = severity_text;
    if (severity_number !== undefined) rec.severity_number = severity_number;
    if (traced) {
      rec.trace_id = pick(rng, traces);
      rec.span_id = hex(rng, 16);
    }
    if (rng() < 0.1) rec.event_name = pick(rng, EVENTS);
    if (body !== undefined) rec.body = body;
    return rec;
  }
}

function stackTrace(rng: Rng, frames: number): string {
  const lines: string[] = ['java.lang.IllegalStateException: request failed'];
  for (let i = 0; i < frames; i++)
    lines.push(`\tat com.example.${pick(rng, ['cart', 'pay', 'db', 'http'])}.${pick(rng, FUNCTIONS)}(Source.java:${int(rng, 10, 900)})`);
  return lines.join('\n');
}

const CITIES = ['Zürich', 'São Paulo', 'München', 'Kraków', 'Ünïcode-Größe', 'Reykjavík', 'Malmö', 'ÅLESUND', 'Québec', 'Athens', 'OSLO'];

/** The marked records of each hour of the first service, by their place in the hour. */
const LAB_CASES: readonly LabCase[] = ['megabyte-body', 'unreadable', 'json-body', 'formula-values', 'cut-record', 'too-large'];

/** A JSON text body of about 20 KB from a hash: nested objects, an array of 300 items, long strings. */
function jsonBody(h: number): string {
  const items: unknown[] = [];
  for (let k = 0; k < 300; k++) items.push({ sku: `SKU-${(h + k * 7919) % 100_000}`, qty: 1 + ((h >>> k % 16) % 5), price: ((h + k * 31) % 10_000) / 100, gift: k % 17 === 0 });
  return JSON.stringify({
    event: 'checkout.completed',
    order: {
      id: `ord-${h.toString(16)}`,
      customer: { id: `cust-${h % 9973}`, name: 'Ünïcode Größe', address: { street: '1 Example Way', city: CITIES[h % CITIES.length], geo: { lat: 47.37, lon: 8.54 } } },
      items,
      totals: { net: (h % 100_000) / 100, tax: (h % 2_000) / 100, currency: 'EUR' },
    },
    note: `${'a long note that goes on and on, '.repeat(60)}end`,
    trace: { depth: { one: { two: { three: { four: { five: 'deep' } } } } } },
    empty: { list: [], map: {}, nothing: null },
  });
}

const HUGE_FIRST_LINE = 'java.lang.OutOfMemoryError: a heap dump follows';
/** The size of a `megabyte-body` record's body, at least. */
export const HUGE_BODY_BYTES = 1_500_000;
const hugeBodies = new Map<string, string>();

/** The whole body of a `megabyte-body` record: made when asked, a few kept. */
export function hugeBody(rec: FakeRecord): string {
  let b = hugeBodies.get(rec.id);
  if (b !== undefined) return b;
  const lines = [HUGE_FIRST_LINE];
  let n = HUGE_FIRST_LINE.length;
  for (let i = 0; n < HUGE_BODY_BYTES; i++) {
    const line = `\tat com.example.heap.Frame${i}.run(Source.java:${10 + (i % 900)})`;
    lines.push(line);
    n += line.length + 1;
  }
  b = lines.join('\n');
  if (hugeBodies.size >= 4) hugeBodies.clear();
  hugeBodies.set(rec.id, b);
  return b;
}

/** Parses a record id made by the fake; `null` when it is not one. */
export function parseId(id: string): { t: bigint; svc: number; rank: number } | null {
  const m = /^(\d{1,25})\.(\d{1,4})\.(\d{1,6})$/.exec(id);
  if (!m) return null;
  return { t: BigInt(m[1]!), svc: Number(m[2]), rank: Number(m[3]) };
}

const datasets = new Map<string, Dataset>();

export function dataset(name: DataName, seed: number): Dataset {
  const k = `${name}:${seed}`;
  let d = datasets.get(k);
  if (!d) {
    d = new Dataset(DATA_SPECS[name], seed);
    datasets.set(k, d);
  }
  return d;
}
