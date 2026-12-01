// The record feature: the panel of one record, its OTLP JSON, and "around this record" (design 3.6).

import type { SlotContribution } from '../../app/slots';
import { RecordPanel } from './RecordPanel';

export const slots: SlotContribution[] = [{ slot: 'record', order: 0, Component: RecordPanel }];
