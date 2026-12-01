// The way into "similar lines": an action in the bar that opens the view in a dialog. The frame has no
// place for a view over the list, so the bar's shared slot carries it (see the report).

import { useState } from 'react';
import { Dialog, DialogContent, DialogTrigger } from '../../components/ui/Dialog';
import { num } from '../../lib/coverage';
import { useLoadedCount } from '../../state/rows';
import { useAddress } from '../../state/store';
import { SimilarView } from './SimilarView';

export function SimilarButton() {
  const n = useLoadedCount();
  const { main } = useAddress();
  const [open, setOpen] = useState(false);
  const why = main === 'services' ? 'Similar lines groups the rows of the logs view; switch to Logs.' : n === 0 ? 'No rows are loaded yet.' : null;
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger
        className="rounded border border-line px-1.5 disabled:opacity-50"
        disabled={why !== null}
        title={why ?? `Group the ${num(n)} loaded rows by pattern`}
        data-testid="similar-open"
      >
        Similar lines
      </DialogTrigger>
      <DialogContent title={`Similar lines among the ${num(n)} loaded rows`}>
        {open ? <SimilarView onOpenRecord={() => setOpen(false)} /> : null}
      </DialogContent>
    </Dialog>
  );
}
