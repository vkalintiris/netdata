// One field in any section of the panel: open or close its values, a number about it, pin, add a condition
// (the query bar's builder opens for it), and the shared menu (copy name, pin, show as column, open its
// values). The short name is shown; the full path is in the tooltip, the menu and every request.

import type { ReactNode } from 'react';
import { FieldMark } from '../../components/FieldMark';
import { ValueMenu } from '../../components/ValueMenu';
import { Tooltip } from '../../components/ui/Tooltip';
import { shortName } from '../../lib/fieldpath';
import { openConditionBuilder } from '../../state/actions';
import { FIELD_NOTES } from './model';

const iconButton =
  'shrink-0 rounded px-0.5 leading-5 text-muted hover:bg-bg hover:text-fg focus-visible:outline-2 focus-visible:outline-accent';

export function FieldRow({
  path,
  open,
  pinned,
  info,
  infoTitle,
  onToggleOpen,
  onTogglePin,
  index,
}: {
  path: string;
  open: boolean;
  pinned: boolean;
  /** A short number: a share of loaded rows, or a count of services. */
  info?: ReactNode;
  /** What `info` means in words: the tooltip, and what a screen reader says instead of `info`. */
  infoTitle?: string;
  onToggleOpen: () => void;
  onTogglePin: () => void;
  /** The place in a list that moves with the arrow keys. */
  index?: number;
}) {
  const short = shortName(path);
  const note = FIELD_NOTES[path];
  return (
    <div className="flex min-w-0 flex-col" data-testid="field-row" data-path={path}>
      <div className="flex min-w-0 items-center gap-1">
        <Tooltip content={path}>
          <button
            type="button"
            aria-expanded={open}
            aria-label={`${open ? 'Close' : 'Open'} the values of ${short}`}
            data-row-index={index}
            onClick={onToggleOpen}
            className="flex min-w-0 flex-1 items-center gap-1 rounded px-0.5 text-left hover:bg-bg focus-visible:outline-2 focus-visible:outline-accent"
          >
            <span aria-hidden className="w-3 shrink-0 text-center text-muted">
              {open ? '▾' : '▸'}
            </span>
            <FieldMark path={path} />
            <span className="min-w-0 truncate">{short}</span>
          </button>
        </Tooltip>
        {info !== undefined ? (
          <span className="shrink-0 text-xs tabular-nums text-muted" title={infoTitle}>
            <span aria-hidden={infoTitle ? true : undefined}>{info}</span>
            {infoTitle ? <span className="sr-only">{infoTitle}</span> : null}
          </span>
        ) : null}
        <button type="button" className={iconButton} aria-pressed={pinned} aria-label={`${pinned ? 'Unpin' : 'Pin'} ${short}`} onClick={onTogglePin}>
          <span aria-hidden>{pinned ? '★' : '☆'}</span>
        </button>
        <button type="button" className={iconButton} aria-label={`Add a condition on ${short}`} title="Add a condition" onClick={() => openConditionBuilder(path)}>
          <span aria-hidden>+</span>
        </button>
        <ValueMenu fieldKey={path}>
          <button type="button" className={iconButton} aria-label={`More actions for ${short}`}>
            <span aria-hidden>⋯</span>
          </button>
        </ValueMenu>
      </div>
      {note ? (
        <div className="pl-4 text-xs text-muted" data-testid="field-note">
          {note}
        </div>
      ) : null}
    </div>
  );
}
