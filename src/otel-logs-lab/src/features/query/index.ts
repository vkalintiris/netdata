import type { SlotContribution } from '../../app/slots';
import { QueryBar } from './QueryBar';

export const slots: SlotContribution[] = [{ slot: 'query', order: 0, Component: QueryBar }];
