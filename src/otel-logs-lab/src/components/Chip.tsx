// The chip of a condition (design 3.2): the short name with the mark of its level, the operator in
// words, the values; "searched" when the plugin reads rows for it; when refused, what is wrong in plain
// words (by the refusal's code) with the server's own message behind an info mark.

import type { Condition } from '../api/wire';
import { describeCondition } from '../state/query';
import { encodeCondition } from '../state/address';
import type { Refusal } from '../state/outcome';
import { FieldMark } from './FieldMark';
import { Info } from './Info';
import { refusalWords } from './refusal';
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
  /**
   * The server's refusal of this condition (`useMarks(...).refusals`): plain words by its code, the message
   * behind an info mark. A bare message is the former form (`refused`), shown as it was until the query bar
   * passes the refusal.
   */
  error?: Refusal | string;
  onRemove?: () => void;
  onEdit?: () => void;
}) {
  const d = describeCondition(condition);
  const refusal = error && typeof error !== 'string' ? error : null;
  const words = refusal ? refusalWords(refusal.code) : typeof error === 'string' ? error : null;
  const tip = (
    <span>
      {condition.key}
      {searched ? <span className="block">searched: slower over long ranges</span> : null}
      {words ? <span className="block">{words}</span> : null}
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
      {words ? (
        <span className="inline-flex min-w-0 items-center gap-1 text-xs text-red-700 dark:text-red-300" data-testid="chip-refusal">
          <span>{words}</span>
          {refusal ? <Info label="What the agent said">{refusal.message}</Info> : null}
        </span>
      ) : null}
      {onRemove ? (
        <button type="button" aria-label={`Remove the condition on ${d.name}`} className="px-0.5 text-muted hover:text-fg" onClick={onRemove}>
          ×
        </button>
      ) : null}
    </span>
  );
}
