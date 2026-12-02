// "Copy link" (design 3.7): the exact view by default; "with a live range" as the second choice. The
// confirmation is a toast (`notify`), so nothing moves in the bar; a refused clipboard opens a dialog with
// the link to copy by hand.

import { Menu, MenuContent, MenuItem, MenuTrigger } from '../../components/ui/Menu';
import { notify } from '../../state/announce';
import { addressStore, useAddressState } from '../../state/store';
import { copyText, hasLiveChoice, linkSearch, linkUrl, type LinkKind } from './link';
import { openDialog } from './ui';

/** Copies a link of `kind`, then confirms it or offers it to copy by hand. */
export async function copyLink(kind: LinkKind): Promise<boolean> {
  const url = linkUrl(linkSearch(addressStore().get(), kind, addressStore().now()));
  const copied = await copyText(url);
  if (copied) notify(kind === 'exact' ? 'Link copied: it opens this range and this place in the list.' : 'Link copied with the live range.');
  else openDialog({ kind: 'link', url });
  return copied;
}

const btn = 'h-7 rounded border border-line px-1.5';

export function CopyLink() {
  const state = useAddressState();
  const live = hasLiveChoice(state);
  return (
    <span className="inline-flex" data-testid="copy-link">
      <button
        type="button"
        className={`${btn} rounded-r-none`}
        onClick={() => void copyLink('exact')}
        title="A link to this view: the range made fixed, the list starting where it is"
      >
        Copy link
      </button>
      <Menu>
        <MenuTrigger className={`${btn} rounded-l-none border-l-0`} aria-label="More ways to copy a link">
          ▾
        </MenuTrigger>
        <MenuContent label="Copy a link">
          <MenuItem onSelect={() => void copyLink('exact')}>Copy link to exactly this view</MenuItem>
          <MenuItem disabled={!live} onSelect={() => void copyLink('live')}>
            {live ? 'Copy link that follows the present (live range)' : 'Copy link with a live range (the range is fixed)'}
          </MenuItem>
        </MenuContent>
      </Menu>
    </span>
  );
}
