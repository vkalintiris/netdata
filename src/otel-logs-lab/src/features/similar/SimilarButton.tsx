// The way into "similar lines": a button in the bar's `tools` area (the "⋯" menu on narrow windows). It
// keeps the rows the list holds, then opens the view over the list (`openListView`, a history step). While
// the view is open, the button closes it.

import { useQuery } from '../../state/query';
import { openListView } from '../../state/actions';
import { useLoadedCount } from '../../state/rows';
import { useAddressParams } from '../../state/store';
import { num } from '../../lib/coverage';
import { keepListRows, sampleKey } from './sample';

export const SIMILAR_VIEW = 'similar';

export function SimilarButton() {
  const n = useLoadedCount();
  const { main, lv, order } = useAddressParams('main', 'lv', 'order');
  const query = useQuery();
  const open = lv === SIMILAR_VIEW;
  const why = main === 'services' ? 'Similar lines groups the lines of the logs view; switch to Logs.' : null;
  const words = open ? 'Close similar lines and go back to the list' : n > 0 ? `Group the ${num(n)} loaded lines by pattern` : 'Group the lines by pattern';
  return (
    <button
      type="button"
      className={`h-7 w-[6.5rem] rounded border px-1.5 disabled:opacity-50 ${open ? 'border-accent bg-accent text-accent-fg' : 'border-line'}`}
      disabled={why !== null}
      aria-pressed={open}
      title={why ?? words}
      aria-label={why ?? words}
      data-testid="similar-open"
      onClick={() => {
        if (open) return openListView(null);
        keepListRows(sampleKey(query, order));
        openListView(SIMILAR_VIEW);
      }}
    >
      Similar lines
    </button>
  );
}
