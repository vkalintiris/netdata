// The mark of the level a field lives at: resource, scope, attribute, body or the record itself.

import { FIELD_LEVEL_LOOK, fieldLevel } from '../lib/fieldpath';

/**
 * Screen readers hear the level's name (the letter is only for the eye). `silent`: they hear nothing of the
 * mark, for an option or a row whose name already says the level.
 */
export function FieldMark({ path, silent = false }: { path: string; silent?: boolean }) {
  const look = FIELD_LEVEL_LOOK[fieldLevel(path)];
  return (
    <span
      title={look.name}
      aria-hidden={silent ? true : undefined}
      className="inline-flex h-4 min-w-4 items-center justify-center rounded-sm border border-line px-0.5 font-mono text-[10px] leading-none text-muted"
    >
      <span aria-hidden>{look.letter}</span>
      {silent ? null : <span className="sr-only">{look.name}</span>}
    </span>
  );
}
