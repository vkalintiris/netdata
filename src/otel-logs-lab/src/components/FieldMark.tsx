// The mark of the level a field lives at: resource, scope, attribute, body or the record itself.

import { FIELD_LEVEL_LOOK, fieldLevel } from '../lib/fieldpath';

export function FieldMark({ path }: { path: string }) {
  const look = FIELD_LEVEL_LOOK[fieldLevel(path)];
  return (
    <span
      title={look.name}
      className="inline-flex h-4 min-w-4 items-center justify-center rounded-sm border border-line px-0.5 font-mono text-[10px] leading-none text-muted"
    >
      <span aria-hidden>{look.letter}</span>
      <span className="sr-only">{look.name}</span>
    </span>
  );
}
