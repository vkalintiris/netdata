// Records answers of the real `otel-logs` plugin into `fixtures/`, for the validator and request-layer tests.
//
//   node scripts/record-fixtures.mjs <qd|qp|live> <agent URL> <token file>
//
// `qd` is the agent holding one day of logs (2026-10-27 UTC); `qp` the mixed set with write-ahead files;
// `live` the same agent while streams write into it: answers over the last minutes, from unfinished files.
// The token is read from the file and sent as a bearer token; it never reaches a fixture. The machine and
// instance ids inside record ids become stable stand-ins, and every value of the data is scrubbed (see
// `fixtures/README.md`, "Scrubbed values"): the data comes from public feeds, but it is third parties' content.

import { createHmac } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

const [set, agent, tokenFile] = process.argv.slice(2);
if (!set || !agent || !tokenFile) {
  console.error('usage: node scripts/record-fixtures.mjs <qd|qp|live> <agent URL> <token file>');
  process.exit(2);
}

const out = resolve(import.meta.dirname, '..', 'fixtures');
mkdirSync(out, { recursive: true });

/** One raw exchange with the agent: the body as sent, the status and the parsed answer (or the text). */
async function call(body) {
  const token = readFileSync(tokenFile, 'utf8').trim();
  const started = performance.now();
  const response = await fetch(`${agent}/api/v3/function?function=otel-logs&timeout=30`, {
    method: 'POST',
    headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
    body: typeof body === 'string' ? body : JSON.stringify(body),
  });
  const text = await response.text();
  let answer;
  try {
    answer = JSON.parse(text);
  } catch {
    answer = text;
  }
  return { request: body, http: response.status, ms: Math.round(performance.now() - started), answer };
}

// The machine and instance ids of the producing agent sit in every file stem: `<t>:<machine>-<instance>-…`.
const machines = new Map();
function standIn(hex) {
  if (!machines.has(hex)) machines.set(hex, String(machines.size + 1).padStart(32, '0'));
  return machines.get(hex);
}

function replaceAgentIds(value) {
  const text = JSON.stringify(value).replace(
    /\b([0-9a-f]{32})-([0-9a-f]{32})-(\d{5}-\d{10}-[0-9a-f]{16})\b/g,
    (_m, a, b, rest) => `${standIn(a)}-${standIn(b)}-${rest}`,
  );
  return JSON.parse(text);
}

// ---- Scrubbed values ----------------------------------------------------------------------------------------
//
// A value maps to its stand-in by a keyed hash of the value alone, so equal values stay equal in every fixture,
// in requests and answers alike. The stand-in keeps the shape: letters stay letters of the same case but only
// from LOWER/UPPER (no vowel, so a real word does not survive and the fixture test can tell a stand-in apart),
// digits stay digits (a leading 0 stays 0, any other leading digit stays non-zero), whitespace and ASCII
// punctuation stay in place, URL schemes and DID methods stay, the first octet of a dotted IPv4 becomes 0, 10 or
// 240 by its length, and a value that parses as a JSON text is scrubbed inside (keys kept).

const KEY = 'otel-logs-lab fixture scrub v1';
const LOWER = 'jkqvwxz';
const UPPER = LOWER.toUpperCase();
const DIGITS = '0123456789';

/** Keys whose values are kept: the plugin's own fields and the names of our own collectors and feeds. */
const KEPT_KEYS = new Set([
  'level',
  'severity_text',
  'severity_number',
  'flags',
  't_source',
  'event_name',
  'service.name',
  'service.namespace',
  'resource.attributes.service.name',
  'resource.attributes.service.namespace',
]);
const kept = (key) => typeof key === 'string' && KEPT_KEYS.has(key);

/** Spans kept as they are inside a scrubbed value: URL schemes and DID methods. */
const KEPT_SPANS = /(?<![A-Za-z0-9])(?:https?|wss?|at)(?=:\/\/)|(?<![A-Za-z0-9])did:(?:plc|web):/g;

function hashBytes(value, n) {
  const out = [];
  for (let block = 0; out.length < n; block++) out.push(...createHmac('sha256', KEY).update(`${block}\u0000${value}`).digest());
  return out;
}

const standIns = new Map();

/** The stand-in of one value: deterministic in the value alone. */
function scrubString(value) {
  if (value.length <= 2 || value === 'true' || value === 'false' || value === 'null') return value;
  let done = standIns.get(value);
  if (done === undefined) {
    done = scrubJsonText(value) ?? scrubChars(value);
    standIns.set(value, done);
  }
  return done;
}

function scrubChars(value) {
  const keep = new Set();
  for (const m of value.matchAll(KEPT_SPANS)) for (let i = m.index; i < m.index + m[0].length; i++) keep.add(i);
  const points = [...value];
  const bytes = hashBytes(value, points.length);
  let out = '';
  let offset = 0;
  for (const [i, ch] of points.entries()) {
    const b = bytes[i];
    const leading = !/[0-9]$/.test(out);
    if (keep.has(offset)) out += ch;
    else if (/\p{Nd}/u.test(ch)) out += leading ? (ch === '0' ? '0' : DIGITS[1 + (b % 9)]) : DIGITS[b % 10];
    else if (/\p{Lu}/u.test(ch)) out += UPPER[b % UPPER.length];
    else if (/[\p{L}\p{M}]/u.test(ch)) out += LOWER[b % LOWER.length];
    else if (/\s/u.test(ch) || /^[\x21-\x7e]$/.test(ch)) out += ch;
    else out += '*'.repeat(ch.length);
    offset += ch.length;
  }
  return out.replace(/(?<![0-9.])(\d{1,3})(\.\d{1,3}){3}(?![0-9.])/g, (ip, first) => ['0', '10', '240'][first.length - 1] + ip.slice(first.length));
}

/** Digits of a number inside a JSON text: the same length, still a JSON number. */
function scrubNumberText(text) {
  if (text.replace(/\D/g, '').length <= 2) return text;
  const bytes = hashBytes(text, text.length);
  let out = '';
  for (const [i, ch] of [...text].entries()) {
    if (!/[0-9]/.test(ch)) out += ch;
    else if (/[0-9]$/.test(out)) out += DIGITS[bytes[i] % 10];
    else out += ch === '0' ? '0' : DIGITS[1 + (bytes[i] % 9)];
  }
  return out;
}

/** A value that is a JSON object, array or string: its strings and numbers scrubbed, its keys kept. */
function scrubJsonText(value) {
  if (!/^\s*[[{"]/.test(value)) return undefined;
  try {
    JSON.parse(value);
  } catch {
    return undefined;
  }
  let out = '';
  let i = 0;
  while (i < value.length) {
    const ch = value[i];
    if (ch === '"') {
      let j = i + 1;
      while (value[j] !== '"') j += value[j] === '\\' ? 2 : 1;
      const literal = value.slice(i, j + 1);
      const isKey = /^\s*:/.test(value.slice(j + 1));
      out += isKey ? literal : JSON.stringify(scrubString(JSON.parse(literal)));
      i = j + 1;
    } else if (/[-0-9]/.test(ch)) {
      const m = /^-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/.exec(value.slice(i));
      out += scrubNumberText(m[0]);
      i += m[0].length;
    } else {
      out += ch;
      i++;
    }
  }
  try {
    JSON.parse(out);
    return out;
  } catch {
    return undefined;
  }
}

/** `[key, value]` pairs of row fields, resources and scope attributes: the value scrubbed unless its key is kept. */
function scrubPairs(pairs) {
  for (const p of pairs ?? []) if (typeof p[1] === 'string' && !kept(p[0])) p[1] = scrubString(p[1]);
}

const ROW_KEPT = new Set(['id', 't', 't_source', 'resource', 'scope', 'severity_text', 'severity_number', 'level', 'observed', 'event_name', 'flags']);

function scrubRow(row) {
  for (const [k, v] of Object.entries(row)) {
    if (k === 'fields') scrubPairs(v);
    else if (!ROW_KEPT.has(k) && typeof v === 'string') row[k] = scrubString(v);
  }
}

function scrubScope(scope) {
  if (!scope) return;
  if (typeof scope.version === 'string') scope.version = scrubString(scope.version);
  scrubPairs(scope.attributes);
}

function scrubConditions(where) {
  for (const c of where ?? []) {
    if (kept(c.key)) continue;
    if (typeof c.value === 'string') c.value = scrubString(c.value);
    if (Array.isArray(c.values)) c.values = c.values.map((v) => (typeof v === 'string' ? scrubString(v) : v));
  }
}

function scrubRequest(r) {
  if (!r || typeof r !== 'object') return;
  scrubConditions(r.query?.where);
  scrubConditions(r.where);
  if (r.query?.text && typeof r.query.text.value === 'string') r.query.text.value = scrubString(r.query.text.value);
  // A `fields` term is a fragment of a field name; a `suggest` term is a fragment of a value of its key.
  if (r.op === 'suggest' && typeof r.term === 'string' && !kept(r.key)) r.term = scrubString(r.term);
}

function scrubAnswer(request, a) {
  if (!a || typeof a !== 'object' || a.error || a.errorMessage) return;
  for (const row of a.rows ?? []) scrubRow(row);
  if (a.record) scrubRow(a.record);
  for (const res of a.resources ?? []) scrubPairs(res);
  if (Array.isArray(a.resource)) scrubPairs(a.resource);
  for (const s of a.scopes ?? []) scrubScope(s);
  scrubScope(a.scope);
  // R10: series names once (buckets hold positions into them).
  if (a.timeline && !kept(a.timeline.by) && Array.isArray(a.timeline.series)) {
    a.timeline.series = a.timeline.series.map((v) => (typeof v === 'string' ? scrubString(v) : v));
  }
  if (Array.isArray(a.values)) {
    if (request?.op === 'suggest') {
      if (!kept(request.key)) a.values = a.values.map((v) => (typeof v === 'string' ? scrubString(v) : v));
    } else {
      for (const v of a.values) {
        if (kept(v.key)) continue;
        for (const p of v.values ?? []) if (typeof p[0] === 'string') p[0] = scrubString(p[0]);
      }
    }
  }
}

/** The strings of a request that scrubbing changed: a refusal's message must quote none of them. */
function scrubbedRequestValues(original, scrubbed) {
  const out = [];
  const walk = (o, s) => {
    if (typeof o === 'string') {
      if (o !== s) out.push(o);
    } else if (o && typeof o === 'object') for (const k of Object.keys(o)) walk(o[k], s?.[k]);
  };
  walk(original, scrubbed);
  return out;
}

// ---- Relations a request asks for, checked again on the scrubbed exchange ------------------------------------

/** The values of `key` in a row: its fields, its own members, or its resource. */
function rowValues(answer, row, key) {
  if (key.startsWith('resource.attributes.')) {
    const name = key.slice('resource.attributes.'.length);
    return (answer.resources?.[row.resource] ?? []).filter((p) => p[0] === name).map((p) => p[1]);
  }
  if (typeof row[key] === 'string') return [row[key]];
  return row.fields.filter((p) => p[0] === key).map((p) => p[1]);
}

function allRowValues(answer, row, scope) {
  const fields = row.fields.filter((p) => scope !== 'body' || p[0] === 'body' || p[0].startsWith('body.')).map((p) => p[1]);
  if (scope === 'body') return fields;
  const own = Object.entries(row).filter(([k, v]) => k !== 'id' && typeof v === 'string').map(([, v]) => v);
  return [...fields, ...own, ...(answer.resources?.[row.resource] ?? []).map((p) => p[1])];
}

/** Why the scrubbed exchange no longer shows what its request asked, or null when it still does. */
function brokenRelation(request, answer) {
  if (!answer || typeof answer !== 'object' || answer.error) return null;
  if (request?.op === 'rows') {
    for (const row of answer.rows ?? []) {
      for (const c of request.query.where ?? []) {
        const vs = rowValues(answer, row, c.key);
        if (c.op === 'contains' && !vs.some((v) => v.includes(c.value))) return `a row lacks \`${c.key}\` containing the term`;
        if (c.op === 'in' && !vs.some((v) => c.values.includes(v))) return `a row lacks \`${c.key}\` in the values`;
      }
      const t = request.query.text;
      if (t) {
        const vs = allRowValues(answer, row, t.scope);
        if (t.match === 'contains' && !vs.some((v) => v.includes(t.value))) return 'a row lacks the free-text term';
        if (t.match === 'equals' && !vs.includes(t.value)) return 'a row lacks a value equal to the free text';
      }
    }
  }
  if (request?.op === 'suggest' && request.term) {
    if ((answer.values ?? []).some((v) => !v.includes(request.term))) return 'a value lacks the term';
  }
  return null;
}

/** Keeps the first `n` items of an array member and says so. */
function trimArray(answer, member, n, notes) {
  const list = answer?.[member];
  if (!Array.isArray(list) || list.length <= n) return;
  notes.push(`${member}: first ${n} of ${list.length}`);
  answer[member] = list.slice(0, n);
}

const written = [];
const unpreserved = [];
function save(name, op, shows, exchanges, trim = {}) {
  const notes = [];
  const lost = [];
  const recorded = exchanges.map((x) => {
    const answer = structuredClone(x.answer);
    for (const [member, n] of Object.entries(trim)) trimArray(answer, member, n, notes);
    if (trim.values && Array.isArray(answer?.values)) {
      for (const v of answer.values) {
        if (Array.isArray(v.values) && v.values.length > trim.values) {
          notes.push(`values of ${v.key}: first ${trim.values} of ${v.values.length}`);
          v.values = v.values.slice(0, trim.values);
          // R10: cut marks are positions in `values`; those of the dropped entries go with them.
          if (Array.isArray(v.cut)) {
            v.cut = v.cut.filter((i) => i < trim.values);
            if (v.cut.length === 0) delete v.cut;
          }
        }
      }
    }
    const request = structuredClone(x.request);
    scrubRequest(request);
    scrubAnswer(x.request, answer);
    const message = answer?.error?.message;
    for (const v of scrubbedRequestValues(x.request, request)) {
      if (message?.includes(v)) throw new Error(`${name}: the refusal's message quotes the scrubbed value \`${v}\``);
    }
    const broken = brokenRelation(request, answer);
    if (broken) lost.push(broken);
    return { request, http: x.http, ms: x.ms, answer };
  });
  if (lost.length) unpreserved.push(`${name}: ${lost.join('; ')}`);
  const fixture = replaceAgentIds({
    name,
    agent: set,
    op,
    shows: lost.length ? `${shows} Relation not preserved by scrubbing: ${lost[0]}.` : shows,
    ...(notes.length ? { trimmed: notes } : {}),
    exchanges: recorded,
  });
  writeFileSync(resolve(out, `${name}.json`), `${JSON.stringify(fixture, null, 1)}\n`);
  written.push(`${name} (${exchanges.map((x) => `${x.http} ${x.ms} ms`).join(', ')})`);
}

/** Follows `next` until the answer is complete or `max` calls were made. */
async function walk(first, max) {
  const exchanges = [await call(first)];
  for (;;) {
    const last = exchanges[exchanges.length - 1];
    const next = last.answer?.status?.next;
    if (!next || exchanges.length >= max) return exchanges;
    exchanges.push(await call({ ...first, next }));
  }
}

const S = 1_000_000_000n;
const ns = (seconds) => (BigInt(seconds) * S).toString();
const svc = 'resource.attributes.service.name';

async function recordQd() {
  // 11:00 to 12:00 UTC of the day, and the whole day.
  const hour = { after: 1793098800, before: 1793102400 };
  const day = { after: 1793059200, before: 1793145600 };
  const q = (w, where = [], text) => ({ ...w, where, ...(text ? { text } : {}) });

  // rows
  const first = await call({ op: 'rows', query: q(hour), limit: 50, direction: 'backward' });
  save('rows-first-page', 'rows', 'The first backward page of an hour: newest first, `next` to continue.', [first], { rows: 5 });
  const cont = await call({ ...first.request, next: first.answer.status.next });
  save('rows-continuation', 'rows', 'The same request with the first page\'s `next`: the following rows.', [first, cont], { rows: 5 });
  save('rows-forward', 'rows', 'A forward page: oldest first from the start of the hour.', [await call({ op: 'rows', query: q(hour), limit: 5, direction: 'forward' })]);
  const at = ns(1793100600);
  save('rows-time-anchor', 'rows', 'Backward and forward pages either side of 11:30:00 (`time` anchor, not inclusive).', [
    await call({ op: 'rows', query: q(hour), limit: 5, direction: 'backward', anchor: { time: at } }),
    await call({ op: 'rows', query: q(hour), limit: 5, direction: 'forward', anchor: { time: at } }),
  ]);
  const anchorId = first.answer.rows[2].id;
  save('rows-id-anchor', 'rows', 'Pages either side of a record id; the backward one inclusive, so the anchor row is its first.', [
    await call({ op: 'rows', query: q(hour), limit: 5, direction: 'backward', anchor: { id: anchorId, inclusive: true } }),
    await call({ op: 'rows', query: q(hour), limit: 5, direction: 'forward', anchor: { id: anchorId } }),
  ]);
  const goneId = anchorId.replace(/-(\d{10})-/, '-9999999999-');
  save('rows-anchor-gone', 'rows', 'An id anchor whose file does not exist: the page continues from its place with `anchor_gone`.', [
    await call({ op: 'rows', query: q(hour), limit: 5, direction: 'backward', anchor: { id: goneId } }),
  ]);
  save('rows-condition', 'rows', 'An `in` condition on a low-class field (`attributes.bgp.type`).', [
    await call({ op: 'rows', query: q(hour, [{ key: 'attributes.bgp.type', op: 'in', values: ['NOTIFICATION'] }]), limit: 5, direction: 'backward' }),
  ]);
  // Terms of `contains` are punctuation, which scrubbing keeps, so the scrubbed rows still contain them.
  save('rows-searched', 'rows', 'A `contains` on a high-class field: `status.searched` names it.', [
    await call({ op: 'rows', query: q(hour, [{ key: 'attributes.bluesky.did', op: 'contains', value: ':' }]), limit: 5, direction: 'backward' }),
  ]);
  save('rows-text-contains', 'rows', 'Free text `contains` over the body (the term `://`).', [
    await call({ op: 'rows', query: q(hour, [], { value: '://', match: 'contains', scope: 'body' }), limit: 5, direction: 'backward' }),
  ]);
  save('rows-text-equals', 'rows', 'Free text `equals` over every field (a whole value, a BGP message type).', [
    await call({ op: 'rows', query: q(hour, [], { value: 'NOTIFICATION', match: 'equals', scope: 'all' }), limit: 5, direction: 'backward' }),
  ]);
  save('rows-max-bytes', 'rows', 'A page cut by `max_bytes` before `limit`.', [
    await call({ op: 'rows', query: q(hour), limit: 50, direction: 'backward', max_bytes: 4096 }),
  ]);
  save('rows-empty', 'rows', 'No match: an empty page, complete.', [
    await call({ op: 'rows', query: q(hour, [{ key: svc, op: 'in', values: ['no-such-service'] }]), limit: 5, direction: 'backward' }),
  ]);
  save('rows-empty-window', 'rows', 'The last hour of the day, which holds no records.', [
    await call({ op: 'rows', query: q({ after: 1793142000, before: 1793145600 }), limit: 5, direction: 'backward' }),
  ]);

  // stats
  const tl = (by) => ({ step: 60, origin: hour.after, ...(by ? { by } : {}) });
  save('stats-timeline-total', 'stats', 'The timeline of an hour in one-minute buckets, every part.', await walk({ op: 'stats', query: q(hour), timeline: tl() }, 40));
  save('stats-timeline-level', 'stats', 'The timeline by `level` (this data has only `info`), every part.', await walk({ op: 'stats', query: q(hour), timeline: tl('level') }, 40));
  save('stats-timeline-service', 'stats', 'The timeline by service name, every part.', await walk({ op: 'stats', query: q(hour), timeline: tl(svc) }, 40));
  save('stats-timeline-mid', 'stats', 'The timeline by a mid-class field (`attributes.bluesky.commit.collection`), every part.', await walk({ op: 'stats', query: q(hour), timeline: tl('attributes.bluesky.commit.collection') }, 40));
  save('stats-values-low-mid-high', 'stats', 'Values of a low, a mid and a high-class field in one request, every part.', await walk({
    op: 'stats',
    query: q(hour),
    values: [{ key: 'attributes.bgp.type' }, { key: 'attributes.bgp.peer_asn' }, { key: 'attributes.bluesky.did' }],
  }, 40), { values: 20 });
  save('stats-day-first-part', 'stats', 'The first part of a whole day: `next`, `remaining`, the covered newest end.', [
    await call({ op: 'stats', query: q(day), timeline: { step: 600, origin: day.after, by: 'level' }, values: [{ key: svc }] }),
  ]);
  // R10: values longer than 256 bytes are cut and marked (a mid-class text field of this data has some).
  save('stats-values-cut', 'stats', 'Values of a text field with values over 256 bytes, its first part: `cut` marks the entries cut at 256 bytes.', [
    await call({ op: 'stats', query: q(hour), values: [{ key: 'body.commit.record.description' }] }),
  ], { values: 50 });
  // R10: series are per answer; the page merges parts by name. Three parts of the day by service.
  save('stats-series-walk', 'stats', 'The day by service in half-hour buckets, its first three parts: each answer names its own `series`.', await walk({
    op: 'stats', query: q(day), timeline: { step: 1800, origin: day.after, by: svc },
  }, 3));
  save('stats-condition-complete', 'stats', 'A timeline and values under a condition, every part.', await walk({
    op: 'stats',
    query: q(hour, [{ key: 'attributes.bgp.type', op: 'in', values: ['NOTIFICATION', 'OPEN'] }]),
    timeline: tl('attributes.bgp.type'),
    values: [{ key: 'attributes.bgp.type' }],
  }, 40));

  // fields
  save('fields-first-part', 'fields', 'The field names of the whole day, limit 20,000: the first part (truncated, `next`).', [
    await call({ op: 'fields', ...day, limit: 20000 }),
  ], { fields: 40 });
  save('fields-complete', 'fields', 'The field names of one service over an hour, every part.', await walk({
    op: 'fields', ...hour, where: [{ key: svc, op: 'in', values: ['ripe-ris-live'] }], limit: 1000,
  }, 40), { fields: 40 });
  save('fields-term', 'fields', 'Field names containing `bgp`.', await walk({ op: 'fields', ...hour, term: 'bgp', limit: 50 }, 40));

  // suggest
  save('suggest-key', 'suggest', 'Values of `attributes.bgp.type`, every part.', await walk({ op: 'suggest', ...hour, key: 'attributes.bgp.type', term: '', limit: 50 }, 40));
  save('suggest-term', 'suggest', 'Values of a mid-class field containing a term (`.`), every part.', await walk({ op: 'suggest', ...hour, key: 'attributes.bluesky.commit.collection', term: '.', limit: 50 }, 40));
  save('suggest-body', 'suggest', 'Values of `body` containing a term.', await walk({ op: 'suggest', ...hour, key: 'body', term: 'a', limit: 20 }, 3));
  save('suggest-level', 'suggest', '`level`: the fixed list, answered without reading files.', [await call({ op: 'suggest', ...hour, key: 'level', term: '', limit: 50 })]);
  save('suggest-no-match', 'suggest', 'No value matches.', await walk({ op: 'suggest', ...hour, key: 'attributes.bgp.type', term: 'zzqqxx', limit: 50 }, 40));
  save('suggest-refused-key', 'suggest', '`trace_id` has no completion: 400 `key_not_allowed`.', [await call({ op: 'suggest', ...hour, key: 'trace_id', term: '', limit: 50 })]);

  // record
  save('record-found', 'record', 'A record found by its id: the row whole, its resource and scope.', [await call({ op: 'record', id: anchorId })]);
  save('record-gone', 'record', 'An id whose file does not exist: `gone`.', [await call({ op: 'record', id: goneId })]);
  save('record-malformed-id', 'record', 'A malformed id: 400 `invalid_id`.', [await call({ op: 'record', id: 'not-an-id' })]);

  // refusals: the values of 1 or 2 characters are kept by scrubbing, so a message that quotes one stays true.
  const rq = (where, extra = {}) => ({ op: 'rows', query: q(hour, where), limit: 5, direction: 'backward', ...extra });
  const refusals = [
    rq([{ key: 'body', op: 'regex', value: '(' }]),
    rq([{ key: 'attributes.bgp.type', op: 'in', values: ['A'] }, { key: 'attributes.bgp.type', op: 'not_in', values: ['B'] }]),
    rq([{ key: 'attributes.bgp.peer_asn', op: 'gt', value: 'ab' }]),
    rq([{ key: 'level', op: 'gte', value: 'loud' }]),
    rq([{ key: 'level', op: 'contains', value: 'in' }]),
    rq([{ key: 'trace_id', op: 'contains', value: 'ab' }]),
    rq([{ key: 'trace_id', op: 'in', values: ['xy'] }]),
    rq([{ key: 'attributes.bgp.type', op: 'in', values: [] }]),
    rq([{ key: 't', op: 'in', values: ['1'] }]),
    rq([{ key: 'attributes.x', op: 'like', value: 'a' }]),
    rq([{ key: 'attributes.x', op: 'contains', value: '' }]),
    { op: 'rows', query: q(hour, [], { value: '', match: 'contains', scope: 'body' }), limit: 5, direction: 'backward' },
    rq([], { limit: 0 }),
    rq([], { direction: 'sideways' }),
    { op: 'rows', query: q({ after: hour.before, before: hour.after }), limit: 5, direction: 'backward' },
    { op: 'stats', query: q(day), timeline: { step: 1, origin: 0 } },
    // R10: a timeline by a field over more than 2,000 buckets, and more than 64 conditions.
    { op: 'stats', query: q(day), timeline: { step: 30, origin: 0, by: 'level' } },
    rq(Array.from({ length: 65 }, (_, i) => ({ key: `attributes.k${i}`, op: 'in', values: ['A'] }))),
    { op: 'stats', query: q(hour) },
    { op: 'fields', ...hour, limit: 5, where: [{ key: 'attributes.bgp.type', op: 'in', values: ['A'] }] },
    rq([], { next: { v: 1, op: 'rows', query: '0000' } }),
    { op: 'nope' },
    '[1,2]',
  ];
  const exchanges = [];
  for (const r of refusals) exchanges.push(await call(r));
  save('refusals', 'rows', 'Every 400 the query bar (and a broken request) can cause: the plugin\'s `{error: {code, message, at}}`, and the agent\'s own body for a request that is not an object.', exchanges);
}

async function recordQp() {
  // qp's records reach into its future (the GitHub archive's own times): its newest hour and its whole set.
  const newest = { after: 1796116800, before: 1796120400 };
  const all = { after: 1795996800, before: 1796126400 };
  save('qp-rows-newest', 'rows', 'The newest hour of the mixed set, where write-ahead files are read.', await walk({ op: 'rows', query: { ...newest, where: [] }, limit: 5, direction: 'backward' }, 3), { rows: 5 });
  save('qp-rows-searched-wal', 'rows', 'A `contains` condition over the newest hour: `searched` with write-ahead files read.', await walk({
    op: 'rows', query: { ...newest, where: [{ key: svc, op: 'contains', value: 'git' }] }, limit: 5, direction: 'backward',
  }, 3), { rows: 5 });
  save('qp-stats-all', 'stats', 'The whole set by service in hourly buckets, every part.', await walk({
    op: 'stats', query: { ...all, where: [] }, timeline: { step: 3600, origin: all.after, by: svc }, values: [{ key: svc }],
  }, 60));
  save('qp-fields-all', 'fields', 'The field names of the whole set: first part.', [await call({ op: 'fields', ...all, limit: 20000 })], { fields: 40 });
  save('qp-suggest-service', 'suggest', 'Values of the service name over the whole set, every part.', await walk({ op: 'suggest', ...all, key: svc, term: '', limit: 50 }, 40));
}

async function recordLive() {
  // The last two minutes of an agent being written to: its newest records are still in write-ahead files.
  const now = Math.floor(Date.now() / 1000);
  const head = { after: now - 120, before: now + 1 };
  const rows = await walk({ op: 'rows', query: { ...head, where: [] }, limit: 5, direction: 'backward' }, 2);
  save('live-rows-head', 'rows', 'The newest rows while records arrive: rows of write-ahead files, `searched` and issues as live mode sees them.', rows, { rows: 5 });
  save('live-rows-head-searched', 'rows', 'A `contains` condition over the last two minutes while records arrive: `searched` over write-ahead files.', await walk({
    op: 'rows', query: { ...head, where: [{ key: svc, op: 'contains', value: 'e' }] }, limit: 5, direction: 'backward',
  }, 2), { rows: 5 });
  save('live-stats-head', 'stats', 'The head count of live mode: the last two minutes by service in 10-second buckets, while records arrive.', await walk({
    op: 'stats', query: { ...head, where: [] }, timeline: { step: 10, origin: head.after, by: svc },
  }, 10));
  const newest = rows[0]?.answer?.rows?.[0]?.id;
  if (newest) save('live-record-wal', 'record', 'A record read from a write-ahead file moments after it arrived.', [await call({ op: 'record', id: newest })]);
}

if (set === 'qd') await recordQd();
else if (set === 'qp') await recordQp();
else if (set === 'live') await recordLive();
else {
  console.error(`unknown set ${set}`);
  process.exit(2);
}
for (const w of written) console.log(w);
for (const u of unpreserved) console.log(`relation not preserved: ${u}`);
