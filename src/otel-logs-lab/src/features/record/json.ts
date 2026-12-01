// A text body that is a JSON object or array, as a tree (design 3.6: "the body: text, or a tree"). The tree
// can be large (a body of megabytes): what is opened at first is capped, and a node draws its first children
// until asked for more.

export type JKind = 'object' | 'array' | 'string' | 'number' | 'boolean' | 'null';

export interface JNode {
  /** The key in its object, or the index in its array. */
  key: string;
  /** A JSON pointer (`/user/tags/0`): unique, and a prefix of its descendants' paths. */
  path: string;
  kind: JKind;
  /** A leaf's value as text (a string without quotes). */
  value: string;
  children: JNode[];
}

/** Children a node draws before "show more". */
export const JSON_FIRST = 100;
/** Nodes opened at first, at most. */
export const JSON_OPEN_BUDGET = 200;

const escapeKey = (k: string) => k.replace(/~/g, '~0').replace(/\//g, '~1');

function nodeOf(key: string, path: string, v: unknown): JNode {
  if (Array.isArray(v)) {
    const children: JNode[] = [];
    for (let i = 0; i < v.length; i++) children.push(nodeOf(String(i), `${path}/${i}`, v[i]));
    return { key, path, kind: 'array', value: '', children };
  }
  if (v !== null && typeof v === 'object') {
    const children: JNode[] = [];
    for (const [k, x] of Object.entries(v)) children.push(nodeOf(k, `${path}/${escapeKey(k)}`, x));
    return { key, path, kind: 'object', value: '', children };
  }
  if (v === null) return { key, path, kind: 'null', value: 'null', children: [] };
  if (typeof v === 'string') return { key, path, kind: 'string', value: v, children: [] };
  return { key, path, kind: typeof v === 'number' ? 'number' : 'boolean', value: String(v), children: [] };
}

/** The first character that is not white space is `{` or `[`: worth trying to parse. */
export function looksLikeJson(text: string): boolean {
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    if (c === 32 || c === 9 || c === 10 || c === 13) continue;
    return c === 123 || c === 91;
  }
  return false;
}

/** The root of a JSON object or array body, or `null` when the text is not one. */
export function parseJsonBody(text: string): JNode | null {
  if (!looksLikeJson(text)) return null;
  try {
    return nodeOf('', '', JSON.parse(text));
  } catch {
    return null;
  }
}

/** A short summary of an inner node: "{3 keys}", "[12 items]". */
export function innerWords(n: JNode): string {
  const c = n.children.length;
  return n.kind === 'array' ? `[${c} ${c === 1 ? 'item' : 'items'}]` : `{${c} ${c === 1 ? 'key' : 'keys'}}`;
}

/**
 * The inner nodes opened at first: breadth first from the top, while the children they would show (each
 * capped at `JSON_FIRST`) fit in the budget. The top level is always shown.
 */
export function initiallyOpen(root: JNode, budget = JSON_OPEN_BUDGET): Set<string> {
  const open = new Set<string>();
  let used = Math.min(root.children.length, JSON_FIRST);
  const queue: JNode[] = root.children.slice(0, JSON_FIRST);
  while (queue.length > 0) {
    const n = queue.shift()!;
    if (n.children.length === 0) continue;
    const shown = Math.min(n.children.length, JSON_FIRST);
    if (used + shown > budget) break;
    used += shown;
    open.add(n.path);
    for (const c of n.children.slice(0, JSON_FIRST)) queue.push(c);
  }
  return open;
}

/** Nodes whose key or value matches, with their subtree; ancestors kept to hold them. */
export function filterJson(nodes: readonly JNode[], term: string): JNode[] {
  const t = term.trim().toLowerCase();
  if (t === '') return [...nodes];
  const out: JNode[] = [];
  for (const n of nodes) {
    if (n.key.toLowerCase().includes(t) || (n.children.length === 0 && n.value.toLowerCase().includes(t))) out.push(n);
    else {
      const children = filterJson(n.children, term);
      if (children.length > 0) out.push({ ...n, children });
    }
  }
  return out;
}

/** The paths of the inner nodes that hold `path` (a node is not its own ancestor). */
export function ancestorsOf(path: string): string[] {
  const out: string[] = [];
  for (let i = path.indexOf('/', 1); i > 0; i = path.indexOf('/', i + 1)) out.push(path.slice(0, i));
  return out;
}
