// The page's two places. In the `tools` area of the bar: copy link, saved searches, the density of the list
// and the shortcut sheet's button (on narrow windows they sit in the frame's ⋯ menu). In the `notice` slot,
// which is always mounted: the connection's line, the explanation of an empty answer, the page's keys, and
// the dialogs those buttons and keys open.

import { useEffect, useState } from 'react';
import { Dialog, DialogContent } from '../../components/ui/Dialog';
import { notify } from '../../state/announce';
import { useShortcuts } from '../../state/keys';
import { ConnectionBanner } from './ConnectionBanner';
import { copyLink, CopyLink } from './CopyLink';
import { densityStore, useDensity } from './density';
import { EmptyState } from './EmptyState';
import { SavedPanel, useSaved, type Renaming } from './SavedSearches';
import { ShortcutSheet } from './ShortcutSheet';
import { OTHER_SHORTCUTS, PAGE_SHORTCUTS } from './shortcuts';
import { currentDialog, openDialog, usePageDialog } from './ui';
import { useKeyboard } from './useKeyboard';

const btn = 'h-7 rounded border border-line px-1.5';

function DensitySwitch() {
  const density = useDensity();
  const compact = density === 'compact';
  return (
    <button
      type="button"
      className={`${btn} ${compact ? 'border-accent bg-accent text-accent-fg' : ''}`}
      aria-pressed={compact}
      onClick={() => {
        densityStore().set(compact ? 'comfortable' : 'compact');
        notify(compact ? 'The list is spaced as usual.' : 'The list is compact.');
      }}
      data-testid="density"
      title={compact ? 'Compact rows: on. Click for the usual spacing.' : 'Compact rows: off. Click for tighter rows.'}
    >
      {compact ? '✓ Compact' : 'Compact'}
    </button>
  );
}

export function PageTools() {
  const { items } = useSaved();
  return (
    <>
      <CopyLink />
      <button type="button" className={btn} onClick={() => openDialog({ kind: 'saved' })} data-testid="saved-trigger" aria-haspopup="dialog">
        Saved{items.length > 0 ? ` (${items.length})` : ''}
      </button>
      <DensitySwitch />
      <button type="button" className={`${btn} w-7`} aria-label="Keyboard shortcuts" aria-keyshortcuts="?" onClick={() => openDialog({ kind: 'help' })} data-testid="help">
        ?
      </button>
    </>
  );
}

function PageDialogs() {
  const dialog = usePageDialog();
  const [renaming, setRenaming] = useState<Renaming | null>(null);
  const onOpenChange = (open: boolean) => {
    if (open) return;
    // Escape while renaming ends the renaming, not the dialog.
    if (renaming) return setRenaming(null);
    openDialog(null);
  };
  return (
    <Dialog open={dialog !== null} onOpenChange={onOpenChange}>
      {dialog?.kind === 'help' ? <ShortcutSheet /> : null}
      {dialog?.kind === 'saved' ? (
        <DialogContent title="Saved searches">
          <SavedPanel onDone={() => openDialog(null)} renaming={renaming} setRenaming={setRenaming} />
        </DialogContent>
      ) : null}
      {dialog?.kind === 'link' ? (
        <DialogContent title="Copy the link">
          <p className="mb-1 text-xs">The browser did not allow copying. Copy the link from here:</p>
          <input
            readOnly
            autoFocus
            aria-label="Link"
            className="w-full rounded border border-line bg-panel px-1 text-xs"
            value={dialog.url}
            data-testid="copy-link-url"
            onFocus={(e) => e.currentTarget.select()}
          />
        </DialogContent>
      ) : null}
    </Dialog>
  );
}

export function PageNotices() {
  useShortcuts(PAGE_SHORTCUTS);
  useShortcuts(OTHER_SHORTCUTS);
  const density = useDensity();
  useEffect(() => {
    document.documentElement.dataset.density = density;
  }, [density]);
  useKeyboard({
    // `?` opens the sheet, and closes it when it is open.
    help: () => openDialog(currentDialog()?.kind === 'help' ? null : { kind: 'help' }),
    saved: () => openDialog({ kind: 'saved' }),
    link: () => void copyLink('exact'),
  });
  return (
    <>
      <ConnectionBanner />
      <EmptyState />
      <PageDialogs />
    </>
  );
}
