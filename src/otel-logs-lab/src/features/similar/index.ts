// Similar lines (design 3.11, inventory U44): the loaded rows grouped by pattern, opened from the bar.

import type { SlotContribution } from '../../app/slots';
import { SimilarButton } from './SimilarButton';

export const slots: SlotContribution[] = [{ slot: 'bar', order: 40, Component: SimilarButton }];
