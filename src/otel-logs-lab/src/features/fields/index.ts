import type { SlotContribution } from '../../app/slots';
import { FieldsPanel } from './FieldsPanel';

export const slots: SlotContribution[] = [{ slot: 'fields', order: 0, Component: FieldsPanel }];
