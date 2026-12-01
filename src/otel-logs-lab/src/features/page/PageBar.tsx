// The page's part of the bar: copy link, saved searches, the density of the list, the shortcut sheet; and,
// on a line of their own, the connection's message and the explanation of an empty answer. It also holds
// the page's key handler, the polite live region, and the fetch watcher that feeds the connection.

import { useEffect, useRef, useState } from 'react';
import { useOwnParams } from '../../state/store';
import { announce, onAnnounce } from './announce';
import { ConnectionBanner } from './ConnectionBanner';
import { connectionMonitor } from './connection';
import { copyLink, CopyLink, type CopyResult } from './CopyLink';
import { densityStore, useDensity } from './density';
import { EmptyState } from './EmptyState';
import { installFetchFeed } from './fetchFeed';
import { SavedSearchesButton } from './SavedSearches';
import { ShortcutSheet } from './ShortcutSheet';
import { useKeyboard } from './useKeyboard';

const btn = 'rounded border border-line px-1.5 py-0.5';

/** The polite live region; empties before each message so that a repeated message is read again. */
export function LiveRegion() {
  const [text, setText] = useState('');
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const off = onAnnounce((t) => {
      setText('');
      clearTimeout(timer);
      timer = setTimeout(() => setText(t), 50);
    });
    return () => {
      off();
      clearTimeout(timer);
    };
  }, []);
  return (
    <div aria-live="polite" role="status" className="sr-only" data-testid="page-announce">
      {text}
    </div>
  );
}

function DensitySwitch() {
  const density = useDensity();
  const next = density === 'compact' ? 'comfortable' : 'compact';
  useEffect(() => {
    document.documentElement.dataset.density = density;
  }, [density]);
  return (
    <button
      type="button"
      className={btn}
      aria-pressed={density === 'compact'}
      onClick={() => {
        densityStore().set(next);
        announce(`The list is ${next}.`);
      }}
      data-testid="density"
      title="The spacing of the list's rows"
    >
      Compact
    </button>
  );
}

/** The page's own watcher feeds the connection until the client reports outcomes itself. */
function useFetchFeed() {
  useEffect(() => installFetchFeed((r) => connectionMonitor().report(r)), []);
}

export function PageBar() {
  const [helpOpen, setHelpOpen] = useState(false);
  const [savedOpen, setSavedOpen] = useState(false);
  const [copied, setCopied] = useState<CopyResult | null>(null);
  const clearTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const [{ main }] = useOwnParams('frame');

  useFetchFeed();

  const onCopied = (r: CopyResult | null) => {
    setCopied(r);
    clearTimeout(clearTimer.current);
    // A confirmation fades; a link to copy by hand stays until closed.
    if (r?.copied) clearTimer.current = setTimeout(() => setCopied(null), 4000);
  };
  useEffect(() => () => clearTimeout(clearTimer.current), []);

  useKeyboard({
    help: () => setHelpOpen((o) => !o),
    saved: () => setSavedOpen(true),
    link: () => void copyLink('exact').then(onCopied),
  });

  return (
    <>
      <span className="inline-flex flex-wrap items-center gap-1" data-testid="page-bar">
        <CopyLink result={copied} onResult={onCopied} />
        <SavedSearchesButton open={savedOpen} onOpenChange={setSavedOpen} />
        {main === 'logs' ? <DensitySwitch /> : null}
        <button type="button" className={btn} aria-label="Keyboard shortcuts" aria-keyshortcuts="?" onClick={() => setHelpOpen(true)} data-testid="help">
          ?
        </button>
      </span>
      <ShortcutSheet open={helpOpen} onOpenChange={setHelpOpen} />
      <ConnectionBanner />
      <EmptyState />
      <LiveRegion />
    </>
  );
}
