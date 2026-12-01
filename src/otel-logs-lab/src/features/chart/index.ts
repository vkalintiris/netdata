import type { SlotContribution } from '../../app/slots';
import { Chart } from './Chart';

export const slots: SlotContribution[] = [{ slot: 'chart', order: 0, Component: Chart }];
