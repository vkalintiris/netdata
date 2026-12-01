import { useAnnouncement, useToasts } from '../state/announce';

/**
 * The page's polite live region, and its visible twin for confirmations (`notify`); mounted once by the
 * page frame. The toasts float over the page and take no room.
 */
export function LiveRegion() {
  const text = useAnnouncement();
  const toasts = useToasts();
  return (
    <>
      <div className="sr-only" role="status" aria-live="polite" data-testid="live-region">
        {text}
      </div>
      <div aria-hidden className="pointer-events-none fixed bottom-10 left-1/2 z-[60] flex -translate-x-1/2 flex-col items-center gap-1" data-testid="toasts">
        {toasts.map((t) => (
          <div key={t.id} className="rounded bg-fg px-3 py-1 text-xs text-bg shadow">
            {t.message}
          </div>
        ))}
      </div>
    </>
  );
}
