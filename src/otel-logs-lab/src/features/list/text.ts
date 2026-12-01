// What a line has room for (design 3.5): as many pairs as fit, values cut to the line, and the free text
// highlighted where it is searched. What a row is made of (service, message, pairs, values, copied text) is
// `lib/row.ts`.

import type { Pair, TextQuery } from '../../api/wire';
import { shortName } from '../../lib/fieldpath';

/** The width of a pair as shown: `name=value` and a space. */
function pairChars(p: Pair): number {
  return shortName(p[0]).length + p[1].length + 2;
}

/**
 * As many pairs as fit `budget` characters; at least one, so that a long first value still shows (the line
 * cuts it). `more` counts the pairs left out.
 */
export function pairsWithin(pairs: readonly Pair[], budget: number): { shown: Pair[]; more: number } {
  const shown: Pair[] = [];
  let used = 0;
  for (const p of pairs) {
    const w = pairChars(p);
    if (shown.length > 0 && used + w > budget) break;
    shown.push(p);
    used += w;
  }
  return { shown, more: pairs.length - shown.length };
}

/** A value cut to what a row can show; the record holds the rest. */
export function clip(text: string, budget: number): string {
  return text.length > budget ? text.slice(0, budget) : text;
}

// ---------------------------------------------------------------------------
// The free text, highlighted where it is searched

export interface Highlight {
  /** Lower case for `contains`; as typed for `equals`. */
  term: string;
  match: TextQuery['match'];
  scope: TextQuery['scope'];
}

export function highlightOf(text: TextQuery | undefined): Highlight | null {
  if (!text || text.value === '') return null;
  return { term: text.match === 'contains' ? text.value.toLowerCase() : text.value, match: text.match, scope: text.scope };
}

/** Whether the free text searches the values of this path (2.1: `body` scope is the body and its leaves). */
export function searches(h: Highlight, path: string): boolean {
  return h.scope === 'all' || path === 'body' || path.startsWith('body.');
}

export interface Segment {
  text: string;
  mark: boolean;
}

/** Splits a value into marked and unmarked parts. */
export function segments(value: string, h: Highlight | null): Segment[] {
  if (!h) return [{ text: value, mark: false }];
  if (h.match === 'equals') return [{ text: value, mark: value === h.term }];
  const lower = value.toLowerCase();
  const out: Segment[] = [];
  let from = 0;
  // Lower-casing keeps the length for the scripts logs use; a mismatch only shifts a mark, never loses text.
  for (let at = lower.indexOf(h.term); at >= 0 && h.term !== ''; at = lower.indexOf(h.term, at + h.term.length)) {
    if (at > from) out.push({ text: value.slice(from, at), mark: false });
    out.push({ text: value.slice(at, at + h.term.length), mark: true });
    from = at + h.term.length;
  }
  if (from < value.length || out.length === 0) out.push({ text: value.slice(from), mark: false });
  return out;
}
