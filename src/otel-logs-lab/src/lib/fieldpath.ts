// Field paths as stored (design 2.1, rule 7): the level a field belongs to and its short name.

/** Where a field lives in an OpenTelemetry record. */
export type FieldLevel = 'resource' | 'scope' | 'attribute' | 'body' | 'record';

export interface FieldLevelLook {
  letter: string;
  name: string;
}

export const FIELD_LEVEL_LOOK: Record<FieldLevel, FieldLevelLook> = {
  resource: { letter: 'R', name: 'resource attribute' },
  scope: { letter: 'S', name: 'scope' },
  attribute: { letter: 'A', name: 'record attribute' },
  body: { letter: 'B', name: 'body' },
  record: { letter: '·', name: 'record field' },
};

/** The per-record keys that are not under a prefix. */
export const RECORD_KEYS = ['severity_text', 'severity_number', 'event_name', 'trace_id', 'span_id', 'level'] as const;

export function fieldLevel(path: string): FieldLevel {
  if (path.startsWith('resource.attributes.')) return 'resource';
  if (path === 'scope.name' || path === 'scope.version' || path.startsWith('scope.attributes.')) return 'scope';
  if (path.startsWith('attributes.')) return 'attribute';
  if (path === 'body' || path.startsWith('body.')) return 'body';
  return 'record';
}

/** The name shown on the page; the full path stays in tooltips, requests and the address. */
export function shortName(path: string): string {
  if (path.startsWith('resource.attributes.')) return path.slice('resource.attributes.'.length);
  if (path.startsWith('scope.attributes.')) return path.slice('scope.attributes.'.length);
  if (path.startsWith('attributes.')) return path.slice('attributes.'.length);
  if (path.startsWith('body.')) return path.slice('body.'.length);
  return path;
}

/** Whether `path` is a key the query accepts (2.1). */
export function isQueryKey(path: string): boolean {
  if ((RECORD_KEYS as readonly string[]).includes(path)) return true;
  if (path === 'body' || path === 'scope.name' || path === 'scope.version') return true;
  for (const prefix of ['resource.attributes.', 'scope.attributes.', 'attributes.', 'body.'])
    if (path.startsWith(prefix) && path.length > prefix.length) return true;
  return false;
}

/** Typing a short name finds the field: does `term` match the path or its short name? */
export function matchesTerm(path: string, term: string): boolean {
  const t = term.toLowerCase();
  return path.toLowerCase().includes(t) || shortName(path).toLowerCase().includes(t);
}
