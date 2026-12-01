// Following live (design 3.8; inventory U32 to U35). It fills the frame's `live` area and owns the address
// parameter `paused`. Nothing runs at import: the loop starts when the control mounts.

import type { SlotContribution } from '../../app/slots';
import { LiveControl } from './LiveControl';

export const slots: SlotContribution[] = [{ slot: 'live', order: 0, Component: LiveControl }];
