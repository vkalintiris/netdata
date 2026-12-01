// Following live (design 3.8; inventory U32 to U35). It fills the slot `bar` after the time feature and
// owns the address parameter `paused`. Nothing runs at import: the loop starts when the control mounts.

import type { SlotContribution } from '../../app/slots';
import { LiveControl } from './LiveControl';

export const slots: SlotContribution[] = [{ slot: 'bar', order: 10, Component: LiveControl }];
