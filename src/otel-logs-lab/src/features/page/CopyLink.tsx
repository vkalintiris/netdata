// "Copy link" in the bar (design 3.7): the exact view by default; "with a live range" as the second choice.

import { useState } from 'react';
import { Menu, MenuContent, MenuItem, MenuTrigger } from '../../components/ui/Menu';
import { addressStore, useAddressState } from '../../state/store';
import { copyText, hasLiveChoice, linkSearch, linkUrl, type LinkKind } from './link';

export type CopyResult = { kind: LinkKind; url: string; copied: boolean };

/** Copies a link of `kind` to the clipboard; the bar shows (and so announces) the outcome. */
export async function copyLink(kind: LinkKind): Promise<CopyResult> {
  const url = linkUrl(linkSearch(addressStore().get(), kind));
  return { kind, url, copied: await copyText(url) };
}

function confirmation(kind: LinkKind): string {
  return kind === 'exact' ? 'Link copied: the range is fixed and the list starts where it is.' : 'Link copied with the live range.';
}

const btn = 'rounded border border-line px-1.5 py-0.5';

export function CopyLink({ result, onResult }: { result: CopyResult | null; onResult: (r: CopyResult | null) => void }) {
  const state = useAddressState();
  const live = hasLiveChoice(state);
  const [busy, setBusy] = useState(false);
  const run = (kind: LinkKind) => {
    setBusy(true);
    void copyLink(kind).then((r) => {
      setBusy(false);
      onResult(r);
    });
  };
  return (
    <span className="inline-flex items-center gap-1" data-testid="copy-link">
      <span className="inline-flex">
        <button type="button" className={`${btn} rounded-r-none`} disabled={busy} onClick={() => run('exact')} title="The range made absolute; the list starts where it is">
          Copy link
        </button>
        <Menu>
          <MenuTrigger className={`${btn} rounded-l-none border-l-0`} aria-label="More ways to copy a link">
            ▾
          </MenuTrigger>
          <MenuContent label="Copy a link">
            <MenuItem onSelect={() => run('exact')}>Copy link to exactly this view</MenuItem>
            <MenuItem disabled={!live} onSelect={() => run('live')}>
              {live ? 'Copy link with a live range' : 'Copy link with a live range (the range is fixed)'}
            </MenuItem>
          </MenuContent>
        </Menu>
      </span>
      {result ? (
        result.copied ? (
          <span role="status" className="text-xs text-muted" data-testid="copy-link-done">
            {confirmation(result.kind)}
          </span>
        ) : (
          <span className="inline-flex items-center gap-1 text-xs">
            <span role="status">Copy it by hand:</span>
            <input
              readOnly
              aria-label="Link"
              className="w-56 rounded border border-line bg-panel px-1"
              value={result.url}
              data-testid="copy-link-url"
              onFocus={(e) => e.currentTarget.select()}
            />
            <button type="button" className={btn} onClick={() => onResult(null)}>
              Close
            </button>
          </span>
        )
      ) : null}
    </span>
  );
}
