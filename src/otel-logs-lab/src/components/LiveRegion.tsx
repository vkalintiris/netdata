import { useAnnouncement } from '../state/announce';

/** The page's polite live region; mounted once by the page frame. */
export function LiveRegion() {
  const text = useAnnouncement();
  return (
    <div className="sr-only" role="status" aria-live="polite" data-testid="live-region">
      {text}
    </div>
  );
}
