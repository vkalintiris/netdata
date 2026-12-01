// The chip of a condition (design 3.2): the short name with the mark of its level, the operator in
// words, the values; "searched" when the plugin reads rows for it; the server's message when refused.

import type { Condition } from '../api/wire';
import { describeCondition } from '../state/query';
import { encodeCondition } from '../state/address';
import { FieldMark } from './FieldMark';
import { Tooltip } from './ui/Tooltip';

export function Chip({
  condition,
  searched = false,
  error,
  onRemove,
  onEdit,
}: {
  condition: Condition;
  searched?: boolean;
  /** The server's message when it refused this condition. */
  error?: string;
  onRemove?: () => void;
  onEdit?: () => void;
}) {
  const d = describeCondition(condition);
  const tip = (
    <span>
      {condition.key}
      {searched ? <span className="block">searched: slower over long ranges</span> : null}
      {error ? <span className="block">{error}</span> : null}
    </span>
  );
  return (
    <span
      data-chip={encodeCondition(condition)}
      data-state={error ? 'error' : searched ? 'searched' : 'ok'}
      className={`inline-flex max-w-full items-center gap-1 rounded border px-1.5 py-0.5 text-sm ${
        error ? 'border-red-600 bg-red-50 dark:bg-red-950' : 'border-line bg-panel'
      }`}
    >
      <Tooltip content={tip}>
        <button type="button" className="inline-flex min-w-0 items-center gap-1 text-left" onClick={onEdit}>
          <FieldMark path={condition.key} />
          <span className="font-medium">{d.name}</span>
          <span className="text-muted">{d.verb}</span>
          {d.values.length > 0 ? (
            <span className="truncate">
              {d.values.map((v, i) => (
                <span key={i}>
                  {i > 0 ? <span className="text-muted">, </span> : null}
                  <span className={v === null ? 'italic text-muted' : ''}>{v === null ? 'no value' : v}</span>
                </span>
              ))}
            </span>
          ) : null}
          {d.suffix ? <span className="text-muted">{d.suffix}</span> : null}
          {searched ? (
            <span className="rounded bg-amber-100 px-1 text-[10px] text-amber-900 dark:bg-amber-900 dark:text-amber-100">searched</span>
          ) : null}
        </button>
      </Tooltip>
      {error ? <span className="text-xs text-red-700 dark:text-red-300">{error}</span> : null}
      {onRemove ? (
        <button type="button" aria-label={`Remove the condition on ${d.name}`} className="px-0.5 text-muted hover:text-fg" onClick={onRemove}>
          ×
        </button>
      ) : null}
    </span>
  );
}
