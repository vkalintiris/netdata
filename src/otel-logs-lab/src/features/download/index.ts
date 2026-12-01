// Download (design 3.11, inventory U45): an action in the bar that opens the download dialog.

import type { SlotContribution } from '../../app/slots';
import { DownloadButton } from './Download';

export const slots: SlotContribution[] = [{ slot: 'bar', order: 50, Component: DownloadButton }];
