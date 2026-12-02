// A runtime check of answers against `wire.ts`, to catch drift between the page and the plugin.
// It returns every problem found, each with the path of the offending value.

import {
  LEVELS,
  isBusy,
  isNanosText,
  type OpName,
} from './wire';

type Check = (v: unknown, path: string, out: string[]) => void;

const describe = (v: unknown) => (v === null ? 'null' : Array.isArray(v) ? 'array' : typeof v);

const fail = (out: string[], path: string, want: string, v: unknown) =>
  out.push(`${path || '<root>'}: expected ${want}, got ${describe(v)}`);

const str: Check = (v, p, o) => {
  if (typeof v !== 'string') fail(o, p, 'string', v);
};
const num: Check = (v, p, o) => {
  if (typeof v !== 'number' || !Number.isFinite(v)) fail(o, p, 'number', v);
};
const count: Check = (v, p, o) => {
  if (typeof v !== 'number' || !Number.isInteger(v) || v < 0) fail(o, p, 'count (integer >= 0)', v);
};
const bool: Check = (v, p, o) => {
  if (typeof v !== 'boolean') fail(o, p, 'boolean', v);
};
const nanos: Check = (v, p, o) => {
  if (!isNanosText(v)) fail(o, p, 'nanoseconds as a decimal string', v);
};
const literal =
  (...allowed: readonly unknown[]): Check =>
  (v, p, o) => {
    if (!allowed.includes(v)) o.push(`${p}: expected one of ${allowed.map((a) => JSON.stringify(a)).join(', ')}, got ${JSON.stringify(v)}`);
  };

const nullable =
  (c: Check): Check =>
  (v, p, o) => {
    if (v !== null) c(v, p, o);
  };

const arr =
  (c: Check): Check =>
  (v, p, o) => {
    if (!Array.isArray(v)) return fail(o, p, 'array', v);
    v.forEach((item, i) => c(item, `${p}[${i}]`, o));
  };

const tuple =
  (...cs: Check[]): Check =>
  (v, p, o) => {
    if (!Array.isArray(v) || v.length !== cs.length) return fail(o, p, `array of ${cs.length}`, v);
    cs.forEach((c, i) => c(v[i], `${p}[${i}]`, o));
  };

const isObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

/** Keys ending in `?` are optional. Unknown keys are reported: they are drift too. */
const obj =
  (shape: Record<string, Check>): Check =>
  (v, p, o) => {
    if (!isObject(v)) return fail(o, p, 'object', v);
    const known = new Set<string>();
    for (const [spec, c] of Object.entries(shape)) {
      const optional = spec.endsWith('?');
      const key = optional ? spec.slice(0, -1) : spec;
      known.add(key);
      if (!(key in v)) {
        if (!optional) o.push(`${p}.${key}: missing`);
        continue;
      }
      c(v[key], `${p}.${key}`, o);
    }
    for (const key of Object.keys(v)) if (!known.has(key)) o.push(`${p}.${key}: unexpected key`);
  };

/** Chooses the shape by the value of a discriminating key. */
const by =
  (key: string, shapes: Record<string, Check>): Check =>
  (v, p, o) => {
    if (!isObject(v)) return fail(o, p, 'object', v);
    const d = v[key];
    const c = typeof d === 'string' || typeof d === 'boolean' ? shapes[String(d)] : undefined;
    if (!c) return void o.push(`${p}.${key}: unknown ${key} ${JSON.stringify(d)}`);
    c(v, p, o);
  };

const window = obj({ after: num, before: num });
const pair = tuple(str, str);

// The plugin always sends `detail` (R3: the first reason, with "(and N more)").
const issue = by('kind', {
  source_failed: obj({ kind: literal('source_failed'), files: count, detail: str }),
  uncounted: obj({ kind: literal('uncounted'), section: literal('timeline', 'values'), key: str, records: count, files: count }),
  remote_unavailable: obj({ kind: literal('remote_unavailable'), files: count, detail: str }),
  budget: obj({ kind: literal('budget'), detail: str }),
  anchor_gone: obj({ kind: literal('anchor_gone'), detail: str }),
  too_large: obj({ kind: literal('too_large'), bytes: count, detail: str }),
});

// Every member but `next` is always sent (R3's `Status`). `wire.ts` keeps some optional so that the page
// reads stand-ins and older answers; the check holds the plugin to what it sends.
const statusShape = obj({
  complete: bool,
  covered: window,
  // Opaque to the page: only its version is checked.
  'next?': (v, p, o) => {
    if (!isObject(v)) return fail(o, p, 'object', v);
    if (typeof v.v !== 'number') o.push(`${p}.v: missing`);
  },
  remaining: obj({ files: count, bytes: count }),
  took_ms: count,
  settled_before: num,
  searched: arr(str),
  issues: arr(issue),
});

/** `next` is present exactly when `complete` is false. */
const status: Check = (v, p, o) => {
  statusShape(v, p, o);
  if (!isObject(v)) return;
  if (v.complete === false && !('next' in v)) o.push(`${p}.next: missing while complete is false`);
  if (v.complete === true && 'next' in v) o.push(`${p}.next: present while complete is true`);
};


const level = nullable(literal(...LEVELS, 'unknown'));

const row = obj({
  id: str,
  t: nanos,
  t_source: literal('record', 'observed'),
  resource: count,
  scope: count,
  'severity_text?': str,
  'severity_number?': str,
  level,
  'trace_id?': str,
  'span_id?': str,
  'observed?': nanos,
  'event_name?': str,
  'flags?': count,
  'body?': str,
  fields: arr(pair),
  'cut?': arr(tuple(str, count)),
});

const scope = obj({ name: nullable(str), version: nullable(str), attributes: arr(pair) });
const resource = arr(pair);

const rowsAnswer: Check = (v, p, o) => {
  obj({ rows: arr(row), resources: arr(resource), scopes: arr(scope), status })(v, p, o);
  if (!isObject(v) || !Array.isArray(v.rows)) return;
  const nRes = Array.isArray(v.resources) ? v.resources.length : 0;
  const nScopes = Array.isArray(v.scopes) ? v.scopes.length : 0;
  v.rows.forEach((r: unknown, i) => {
    if (!isObject(r)) return;
    if (typeof r.resource === 'number' && r.resource >= nRes) o.push(`${p}.rows[${i}].resource: no such resource`);
    if (typeof r.scope === 'number' && r.scope >= nScopes) o.push(`${p}.rows[${i}].scope: no such scope`);
  });
};

// R10: a bucket's `by` holds positions into the answer's `series`.
const bucket = obj({ start: num, end: num, count, 'by?': arr(tuple(count, count)), 'uncounted?': count, 'unlisted?': count });

/** Positions of cut texts: present only when not empty, each naming an entry of `n`. */
function cutPositions(v: unknown, n: number, p: string, o: string[]): void {
  if (!Array.isArray(v)) return;
  if (v.length === 0) o.push(`${p}: present while empty`);
  v.forEach((i: unknown, k) => {
    if (typeof i === 'number' && i >= n) o.push(`${p}[${k}]: no such entry`);
  });
}

const countedValues: Check = (v, p, o) => {
  // Records without the key are in `null`, never among the values.
  obj({ key: str, countable: literal(true), matches: count, null: count, values: arr(tuple(str, count)), truncated: bool, 'cut?': arr(count) })(v, p, o);
  if (isObject(v)) cutPositions(v.cut, Array.isArray(v.values) ? v.values.length : 0, `${p}.cut`, o);
};

const values = by('countable', {
  true: countedValues,
  false: obj({ key: str, countable: literal(false), distinct_at_least: count }),
});

const statsShape = obj({
  'timeline?': obj({ step: num, origin: num, 'by?': str, 'series?': arr(nullable(str)), 'cut?': arr(count), buckets: arr(bucket) }),
  'values?': arr(values),
  status,
});

/**
 * R5's presence rules: `by` on every bucket exactly when the timeline has `by`; `uncounted` and `unlisted`
 * each on every bucket of the answer or on none. R10's: `series` exactly when the timeline has `by`, each
 * text once and `null` only last; a bucket's positions name a series, each once, in the order of `series`.
 */
const statsAnswer: Check = (v, p, o) => {
  statsShape(v, p, o);
  if (!isObject(v) || !isObject(v.timeline) || !Array.isArray(v.timeline.buckets)) return;
  const tl = v.timeline;
  const buckets = v.timeline.buckets.filter(isObject);
  const withBy = 'by' in tl;
  if (('series' in tl) !== withBy) o.push(`${p}.timeline.series: ${withBy ? 'missing while the timeline has by' : 'present while the timeline has no by'}`);
  if ('cut' in tl && !withBy) o.push(`${p}.timeline.cut: present while the timeline has no by`);
  const series = Array.isArray(tl.series) ? tl.series : [];
  const seen = new Set<unknown>();
  series.forEach((name: unknown, i) => {
    if (seen.has(name)) o.push(`${p}.timeline.series[${i}]: listed twice`);
    seen.add(name);
    if (name === null && i !== series.length - 1) o.push(`${p}.timeline.series[${i}]: null before the end`);
  });
  cutPositions(tl.cut, series.length, `${p}.timeline.cut`, o);
  if (Array.isArray(tl.cut)) for (const i of tl.cut) if (typeof i === 'number' && series[i] === null) o.push(`${p}.timeline.cut: names null`);
  buckets.forEach((b, i) => {
    if (('by' in b) !== withBy) o.push(`${p}.timeline.buckets[${i}].by: ${withBy ? 'missing while the timeline has by' : 'present while the timeline has no by'}`);
    if (!Array.isArray(b.by)) return;
    let last = -1;
    b.by.forEach((entry: unknown, k: number) => {
      if (!Array.isArray(entry) || typeof entry[0] !== 'number') return;
      const at = entry[0];
      if (at >= series.length) o.push(`${p}.timeline.buckets[${i}].by[${k}]: no such series`);
      if (at <= last) o.push(`${p}.timeline.buckets[${i}].by[${k}]: not in the order of series`);
      last = at;
    });
  });
  for (const member of ['uncounted', 'unlisted']) {
    const n = buckets.filter((b) => member in b).length;
    if (n > 0 && n < buckets.length) o.push(`${p}.timeline.buckets: ${member} on ${n} of ${buckets.length} buckets`);
  }
};

const fieldsAnswer = obj({
  fields: arr(
    obj({
      key: str,
      kinds: arr(literal('null', 'bool', 'int', 'double', 'str', 'bytes', 'empty_kvlist', 'empty_array')),
      class: literal('low', 'mid', 'high'),
      services: count,
    }),
  ),
  services: count,
  matched: count,
  truncated: bool,
  status,
});

/** R6: `cut` holds indices into `values`, present only when not empty; a full list is complete. */
const suggestAnswer: Check = (v, p, o) => {
  obj({ values: arr(str), truncated: bool, 'cut?': arr(count), status })(v, p, o);
  if (!isObject(v)) return;
  const n = Array.isArray(v.values) ? v.values.length : 0;
  if (Array.isArray(v.cut)) {
    if (v.cut.length === 0) o.push(`${p}.cut: present while empty`);
    v.cut.forEach((i: unknown, k) => {
      if (typeof i === 'number' && i >= n) o.push(`${p}.cut[${k}]: no such value`);
    });
  }
  if (v.truncated === true && isObject(v.status) && v.status.complete !== true) o.push(`${p}.truncated: true while status.complete is not true`);
};

/**
 * R6: found, gone, or not answered (the file cannot be read, or R11's `too_large`); the found row's indices
 * are 0. R11: a found row has `cut` only when its answer was cut, and then not empty.
 */
const recordAnswer: Check = (v, p, o) => {
  if (isObject(v) && 'gone' in v) return obj({ gone: literal(true) })(v, p, o);
  if (isObject(v) && 'issues' in v && !('record' in v)) {
    obj({ issues: arr(issue) })(v, p, o);
    if (Array.isArray(v.issues) && v.issues.length === 0) o.push(`${p}.issues: empty`);
    return;
  }
  obj({ record: row, resource, scope })(v, p, o);
  if (!isObject(v) || !isObject(v.record)) return;
  if (v.record.resource !== 0) o.push(`${p}.record.resource: expected 0`);
  if (v.record.scope !== 0) o.push(`${p}.record.scope: expected 0`);
  if (Array.isArray(v.record.cut) && v.record.cut.length === 0) o.push(`${p}.record.cut: present while empty`);
};

const answers: Record<OpName, Check> = {
  rows: rowsAnswer,
  stats: statsAnswer,
  fields: fieldsAnswer,
  suggest: suggestAnswer,
  record: recordAnswer,
};

const busyAnswer = obj({ status: obj({ busy: literal(true), retry_after_ms: count }) });

/** Problems with an answer of `op`, busy answers included; empty when it matches the wire. */
export function validateAnswer(op: OpName, answer: unknown): string[] {
  const out: string[] = [];
  if (isBusy(answer)) busyAnswer(answer, '', out);
  else answers[op](answer, '', out);
  return out;
}

const errorBody = obj({ error: obj({ code: str, message: str, 'at?': str }) });

export function validateErrorBody(body: unknown): string[] {
  const out: string[] = [];
  errorBody(body, '', out);
  return out;
}
