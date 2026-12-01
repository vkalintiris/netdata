// The mark of a record's level: colour and letter together, and the name for screen readers and on hover.

import type { Level } from '../api/wire';
import { lookOf } from '../lib/level';

export function LevelMark({ level, withName = false }: { level: Level; withName?: boolean }) {
  const look = lookOf(level);
  return (
    <span className="inline-flex items-center gap-1 align-middle" title={look.name} data-level={level ?? 'none'}>
      <span
        aria-hidden
        className="inline-flex h-4 w-4 items-center justify-center rounded-sm font-mono text-[10px] font-bold leading-none text-white"
        style={{ backgroundColor: look.color }}
      >
        {look.letter}
      </span>
      {withName ? <span>{look.name}</span> : <span className="sr-only">{look.name}</span>}
    </span>
  );
}
