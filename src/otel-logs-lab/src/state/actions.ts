// Writes one feature makes to a parameter another feature owns. Each is named for what it does, so that
// the crossing of owners stays visible and in one place.

import { addressStore } from './store';

/** The list (or a link) opens a record; the record panel owns `rec`. */
export function openRecord(id: string): void {
  addressStore().set('record', { rec: id });
}

export function closeRecord(): void {
  addressStore().set('record', { rec: null, around: null });
}
