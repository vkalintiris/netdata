// The loaded rows grouped by pattern (design 3.11). Computed in the page from the store of loaded rows, so
// every number is "among the N loaded rows". A row's pattern depends only on the row, and a row's id is its
// identity, so patterns are remembered per id: a publish that adds a page computes only the new rows.

import { LEVELS, parseNanos, type Level } from '../../api/wire';
import { messageOf, serviceOf } from '../../lib/row';
import { num } from '../../lib/coverage';
import type { LoadedRow } from '../../state/rows';
import { patternOfRow } from './pattern';

export interface PatternGroup {
  pattern: string;
  count: number;
  /** Of the loaded rows, 0 to 1. */
  share: number;
  /** In the order of the levels (trace to fatal), then unknown, then no severity. */
  levels: Level[];
  /** Services with their counts among the group's rows, largest first; `null` is "no service name". */
  services: [service: string | null, count: number][];
  /** The first row of the group in page order. */
  example: LoadedRow;
  first: bigint;
  last: bigint;
  /** Row ids in page order. */
  ids: string[];
}

export interface Grouping {
  /** N: the loaded rows the groups are among. */
  total: number;
  /** Largest first; ties by pattern text, so that the order never depends on timing. */
  groups: PatternGroup[];
}

const LEVEL_ORDER: Level[] = [...LEVELS, 'unknown', null];

/** Remembers each row's pattern by id; `forget` when the question changes, since ids then mean nothing new. */
export class PatternCache {
  private byId = new Map<string, string>();

  patternOf(lr: LoadedRow): string {
    let p = this.byId.get(lr.row.id);
    if (p === undefined) {
      p = patternOfRow(lr.row);
      this.byId.set(lr.row.id, p);
    }
    return p;
  }

  /** Drops the ids not in `rows`, so that the cache stays the size of what is loaded. */
  keepOnly(rows: readonly LoadedRow[]): void {
    if (this.byId.size <= rows.length * 2) return;
    const keep = new Set(rows.map((r) => r.row.id));
    for (const id of this.byId.keys()) if (!keep.has(id)) this.byId.delete(id);
  }

  forget(): void {
    this.byId.clear();
  }

  get size(): number {
    return this.byId.size;
  }
}

interface Acc {
  pattern: string;
  count: number;
  levels: Set<Level>;
  services: Map<string | null, number>;
  example: LoadedRow;
  first: bigint;
  last: bigint;
  ids: string[];
}

export function groupRows(rows: readonly LoadedRow[], cache: PatternCache = new PatternCache()): Grouping {
  const byPattern = new Map<string, Acc>();
  for (const lr of rows) {
    const pattern = cache.patternOf(lr);
    const t = parseNanos(lr.row.t);
    let a = byPattern.get(pattern);
    if (!a) {
      a = { pattern, count: 0, levels: new Set(), services: new Map(), example: lr, first: t, last: t, ids: [] };
      byPattern.set(pattern, a);
    }
    a.count++;
    a.levels.add(lr.row.level);
    const svc = serviceOf(lr);
    a.services.set(svc, (a.services.get(svc) ?? 0) + 1);
    if (t < a.first) a.first = t;
    if (t > a.last) a.last = t;
    a.ids.push(lr.row.id);
  }
  cache.keepOnly(rows);

  const total = rows.length;
  const groups: PatternGroup[] = [];
  for (const a of byPattern.values()) {
    groups.push({
      pattern: a.pattern,
      count: a.count,
      share: total > 0 ? a.count / total : 0,
      levels: LEVEL_ORDER.filter((l) => a.levels.has(l)),
      services: [...a.services.entries()].sort((x, y) => y[1] - x[1] || compareService(x[0], y[0])),
      example: a.example,
      first: a.first,
      last: a.last,
      ids: a.ids,
    });
  }
  groups.sort((x, y) => y.count - x.count || (x.pattern < y.pattern ? -1 : x.pattern > y.pattern ? 1 : 0));
  return { total, groups };
}

/**
 * One sentence that says what the patterns group, when more than half of them are the field names of records
 * without a message, or hold a single line (seen on map bodies: the shapes of events, one pattern per post).
 * `null` otherwise, and with fewer than four patterns, where the list says it plainly.
 */
export function groupingNote(g: Grouping): string | null {
  const n = g.groups.length;
  if (n < 4) return null;
  let fields = 0;
  let single = 0;
  for (const p of g.groups) {
    const f = messageOf(p.example.row) === null;
    const s = p.count === 1;
    // Counted once: a single line without a message is a shape of fields.
    if (f) fields++;
    else if (s) single++;
  }
  if ((fields + single) * 2 <= n) return null;
  const of = (k: number) => `${num(k)} of the ${num(n)} patterns`;
  const fieldsWords = 'are the field names of records without a message (the shape of an event)';
  if (fields > 0 && single > 0) return `These lines repeat few messages: ${of(fields)} ${fieldsWords}, and ${num(single)} more hold a single line.`;
  if (fields > 0) return `These lines repeat few messages: ${of(fields)} ${fieldsWords}.`;
  return `These lines repeat few messages: ${of(single)} hold a single line.`;
}

function compareService(a: string | null, b: string | null): number {
  if (a === b) return 0;
  if (a === null) return 1;
  if (b === null) return -1;
  return a < b ? -1 : 1;
}
