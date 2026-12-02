// Download (design 3.11, inventory U45): a button in the bar's `tools` area and its dialog, kept in the
// always-mounted `notice` slot (the button's menu unmounts on narrow windows).

import type { SlotContribution } from '../../app/slots';
import { DownloadButton, DownloadDialog } from './Download';

export const slots: SlotContribution[] = [
  { slot: 'tools', order: 50, Component: DownloadButton },
  { slot: 'notice', order: 50, Component: DownloadDialog },
];
