import type { SlotContribution } from '../../app/slots';
import { TimeBar } from './TimeBar';

export const slots: SlotContribution[] = [{ slot: 'bar', order: 0, Component: TimeBar }];
