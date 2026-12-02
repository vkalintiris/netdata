// The pattern of a line (design 3.11, "similar lines"): the parts that change from one line to the next
// (numbers, ids, addresses, times, quoted text, long tokens) become placeholders, so that lines made from
// the same statement fall together. Pure and deterministic; the grouping lives in `group.ts`.

import type { Row } from '../../api/wire';
import { shortName } from '../../lib/fieldpath';
import { messageOf, pairKeys } from '../../lib/row';

/** Patterns read the first line of a message, at most this many characters: a stack trace's first line names it. */
export const MAX_CHARS = 1000;

// Order matters: the wider shapes go first, so that a UUID is not read as hexadecimal runs and numbers,
// and a timestamp is not read as numbers.
const RULES: [RegExp, string][] = [
  // Quoted text: what a statement inserts between quotes is a value, whatever it holds.
  [/"(?:[^"\\]|\\.)*"/g, '"<str>"'],
  // Single quotes only at word edges, so that the apostrophe of "can't" opens nothing.
  [/(?<!\w)'(?:[^'\\]|\\.)*'(?!\w)/g, "'<str>'"],
  [/\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi, '<uuid>'],
  // ISO 8601 and the common "date time" forms, with optional fraction and zone.
  [/\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?\b/g, '<time>'],
  [/\b\d{1,2}:\d{2}:\d{2}(?:[.,]\d+)?\b/g, '<time>'],
  // IPv4 with an optional port; IPv6 in its full or compressed form (at least two colons).
  [/\b(?:\d{1,3}\.){3}\d{1,3}(?::\d{1,5})?\b/g, '<ip>'],
  [/(?<![\w:])(?=[0-9a-f:]*\d)[0-9a-f]{0,4}(?::[0-9a-f]{0,4}){2,7}(?![\w:])/gi, '<ip>'],
  // Long tokens with a digit and something not hexadecimal (pure hex is an id, below): keys, encoded blobs,
  // pod names. A slash ends a token, so paths keep their shape.
  [/(?<![\w+=-])(?=[\w+=-]*\d)(?=[\w+=-]*[g-zG-Z_+=-])[\w+=-]{24,}(?![\w+=-])/g, '<long>'],
  [/\b0x[0-9a-f]+\b/gi, '<hex>'],
  // A run of hexadecimal digits that holds both a digit and a letter, eight or more: trace ids, hashes.
  [/\b(?=[0-9a-f]*\d)(?=[0-9a-f]*[a-f])[0-9a-f]{8,}\b/gi, '<hex>'],
  // Any other number, also inside a word ("worker-12", "k481").
  [/\d+(?:\.\d+)?/g, '<num>'],
];

/** The pattern of a text: the first line, its variable parts replaced, spaces collapsed. */
export function patternOfText(text: string): string {
  const nl = text.indexOf('\n');
  let s = (nl >= 0 ? text.slice(0, nl) : text).slice(0, MAX_CHARS);
  for (const [re, by] of RULES) s = s.replace(re, by);
  return s.replace(/\s+/g, ' ').trim();
}

/**
 * The pattern of a record: of its text message; for a record without one, its pairs' keys with the values
 * left out (`user.id=<*> latency_ms=<*>`), since the values of such records are what changes.
 */
export function patternOfRow(row: Row): string {
  const message = messageOf(row);
  if (message !== null) return patternOfText(message);
  const keys = pairKeys(row);
  if (keys.length === 0) return '(empty record)';
  return keys.map((k) => `${shortName(k)}=<*>`).join(' ');
}

const PLACEHOLDER = /"<str>"|'<str>'|<uuid>|<time>|<ip>|<long>|<hex>|<num>/;
/** The shortest fixed text worth searching for: shorter runs match nearly every line. */
export const MIN_FIXED = 4;

/**
 * The longest run of a pattern's fixed text, as it stands in `line` (the message of one of its lines), for
 * a `contains` condition on the body; `null` when the pattern has no such run (a record without a text
 * message has none: its pattern is the names of its fields). Runs are tried longest first, and kept only
 * when the line holds them as they are (the pattern collapsed its spaces).
 */
export function fixedText(pattern: string, line: string | null): string | null {
  if (line === null) return null;
  const first = line.split('\n', 1)[0]!;
  const lower = first.toLowerCase();
  const runs = pattern.split(PLACEHOLDER).map((r) => r.trim());
  runs.sort((a, b) => b.length - a.length);
  for (const run of runs) {
    if (run.length < MIN_FIXED || !/\p{L}/u.test(run)) continue;
    const at = lower.indexOf(run.toLowerCase());
    if (at >= 0) return first.slice(at, at + run.length);
  }
  return null;
}
