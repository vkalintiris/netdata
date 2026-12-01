// Search within one record: every place the term occurs, in the order the panel shows them, so that the
// count, the highlight and "next match" agree. A body can be megabytes: each text is lowered once per record
// and searched with `indexOf`, and the matches are capped.

/** Where text can match: a fact, a field's name, or one value. */
export interface Target {
  /** `f:<fact>`, `n:<path>` (a name), `v:<path>:<i>` (the i-th value), `jn:` and `jv:` (a JSON body's tree). */
  key: string;
  text: string;
  /** Matched too, but not drawn (a name's full path beside its short name): a hit here is one match at -1. */
  alt?: string;
  /** The group that holds it, unfolded when its match is the current one. */
  group: string;
  /** Its entry's place in the group, so that a group drawn in part shows it. */
  entry: number;
  lower?: string;
  altLower?: string;
}

export interface Match {
  key: string;
  /** Where the term starts in the target's text; -1 for the whole target (a full path, a fact). */
  offset: number;
}

export const MATCH_CAP = 10_000;

export interface Found {
  matches: Match[];
  /** More matches exist than were kept. */
  capped: boolean;
  /** The offsets per key, for drawing. */
  byKey: Map<string, number[]>;
}

const NONE: Found = { matches: [], capped: false, byKey: new Map() };

export function findMatches(targets: Target[], term: string, cap = MATCH_CAP): Found {
  const t = term.trim().toLowerCase();
  if (t === '') return NONE;
  const matches: Match[] = [];
  const byKey = new Map<string, number[]>();
  const add = (key: string, offset: number) => {
    matches.push({ key, offset });
    const list = byKey.get(key);
    if (list) list.push(offset);
    else byKey.set(key, [offset]);
  };
  for (const target of targets) {
    target.lower ??= target.text.toLowerCase();
    const before = matches.length;
    for (let i = target.lower.indexOf(t); i >= 0; i = target.lower.indexOf(t, i + t.length)) {
      if (matches.length >= cap) return { matches, capped: true, byKey };
      add(target.key, i);
    }
    if (matches.length === before && target.alt !== undefined) {
      target.altLower ??= target.alt.toLowerCase();
      if (target.altLower.includes(t)) {
        if (matches.length >= cap) return { matches, capped: true, byKey };
        add(target.key, -1);
      }
    }
  }
  return { matches, capped: false, byKey };
}

/** "3 of 12 matches", "1 of 10,000+ matches", "no match". */
export function matchWords(found: Found, current: number): string {
  const n = found.matches.length;
  if (n === 0) return 'no match';
  const total = `${n.toLocaleString('en-US')}${found.capped ? '+' : ''}`;
  return `${current + 1} of ${total} ${n === 1 && !found.capped ? 'match' : 'matches'}`;
}

export interface Segment {
  text: string;
  mark: 'none' | 'match' | 'current';
}

/**
 * The part `[start, end)` of a text cut into plain and marked segments. `offsets` are sorted match starts in
 * the whole text, `len` the term's length, `current` the current match's start (or `null`).
 */
export function segmentsOf(text: string, start: number, end: number, offsets: readonly number[] | undefined, len: number, current: number | null): Segment[] {
  const part = text.slice(start, end);
  if (!offsets || offsets.length === 0 || len === 0) return [{ text: part, mark: 'none' }];
  // The first match that may reach into the part.
  let lo = 0;
  let hi = offsets.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (offsets[mid]! + len <= start) lo = mid + 1;
    else hi = mid;
  }
  const out: Segment[] = [];
  let at = start;
  for (let i = lo; i < offsets.length && offsets[i]! < end; i++) {
    const o = offsets[i]!;
    if (o < 0) continue;
    const s = Math.max(o, at);
    const e = Math.min(o + len, end);
    if (s >= e) continue;
    if (s > at) out.push({ text: text.slice(at, s), mark: 'none' });
    out.push({ text: text.slice(s, e), mark: o === current ? 'current' : 'match' });
    at = e;
  }
  if (at < end) out.push({ text: text.slice(at, end), mark: 'none' });
  return out.length > 0 ? out : [{ text: part, mark: 'none' }];
}
