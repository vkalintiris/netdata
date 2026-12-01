// The query bar (design 3.2): conditions as chips with their builder, and the free text. A change writes
// the address (a history step) and asks nothing itself: the list and the statistics follow the address.

import { useAddressState } from '../../state/store';
import { useQueryModel } from '../../state/query';
import { ConditionBuilder } from './ConditionBuilder';
import { useMarks } from '../../state/outcome';
import { TextBox } from './TextBox';

export function QueryBar() {
  const { address, window: w } = useAddressState();
  const model = useQueryModel();
  const marks = useMarks(model.where, model.text ?? undefined);
  return (
    <div className="flex flex-col gap-1.5" data-testid="query-bar">
      <ConditionBuilder where={model.where} setWhere={model.setWhere} window={w} zone={address.zone} marks={marks} />
      {marks.other ? (
        <span role="alert" className="text-xs text-red-700 dark:text-red-300">
          The plugin refused the query: {marks.other}
        </span>
      ) : null}
      <TextBox
        text={address.q}
        scope={address.qs}
        match={address.qm}
        setText={model.setText}
        searched={marks.searched.has('text')}
        refused={marks.textRefused}
      />
    </div>
  );
}
