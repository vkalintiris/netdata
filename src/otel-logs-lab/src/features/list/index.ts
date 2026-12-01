// The list (design 3.5; inventory U20 to U24 and the list's part of U36). It fills the slot `list`, owns the
// address parameters `view`, `cols`, `order` and `anchor`, and publishes the rows it holds to
// `state/rows.ts`. `listHandle` is what live mode and "go to time" ask of it.

import type { SlotContribution } from '../../app/slots';
import { List } from './List';

export const slots: SlotContribution[] = [{ slot: 'list', order: 0, Component: List }];

export { listHandle, useTopLine, type ListState, type TopLine } from './controller';
