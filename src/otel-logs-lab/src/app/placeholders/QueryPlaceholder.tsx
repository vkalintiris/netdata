// The query bar's placeholder: the chips of the conditions and the free text. The query bar feature
// replaces it (inventory U05 to U09).

import { useState } from 'react';
import { Chip } from '../../components/Chip';
import { useQueryModel } from '../../state/query';

export function QueryPlaceholder() {
  const model = useQueryModel();
  const [draft, setDraft] = useState<string | null>(null);
  const value = draft ?? model.text?.value ?? '';
  return (
    <div className="flex flex-wrap items-center gap-2">
      {model.where.map((c) => (
        <Chip key={`${c.key}/${c.op}`} condition={c} onRemove={() => model.removeCondition(c)} />
      ))}
      <input
        data-testid="query-text"
        aria-label="Free text"
        className="min-w-48 flex-1 rounded border border-line bg-panel px-2 py-0.5"
        placeholder={`Search the ${model.text?.scope === 'all' ? 'values of all fields' : 'body'}`}
        value={value}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (e.key !== 'Enter') return;
          model.setText({ value: value.trim() });
          setDraft(null);
        }}
      />
    </div>
  );
}
