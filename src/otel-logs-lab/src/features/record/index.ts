// The record feature: the panel of one record and its OTLP JSON (design 3.6), and "around this record", a
// view over the list (`lv=around`).

import type { SlotContribution } from '../../app/slots';
import { AROUND_VIEW } from '../../state/actions';
import { AroundView } from './AroundView';
import { RecordPanel } from './RecordPanel';

export const slots: SlotContribution[] = [
  { slot: 'record', order: 0, Component: RecordPanel },
  { slot: 'listview', order: 10, Component: AroundView, view: AROUND_VIEW },
];
