// Services at a glance (design 3.11, inventory U43): fills the slot `services`, shown when `main=services`.

import type { SlotContribution } from '../../app/slots';
import { ServicesView } from './ServicesView';

export const slots: SlotContribution[] = [{ slot: 'services', order: 0, Component: ServicesView }];
