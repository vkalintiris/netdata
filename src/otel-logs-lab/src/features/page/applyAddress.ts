// A local stand-in for a shared action the foundation lacks: opening a whole address (a saved search)
// writes the parameters of every owner. It belongs in `src/state/actions.ts` as `openAddress`. It is one
// history step through `setMany`; the lab's switches stay as they are, since they are the environment and
// not the search.

import { PARAM_NAMES, PARAMS, type Address, type Owner } from '../../state/address';
import { addressStore, type ManyPatch } from '../../state/store';

export function patchesOf(address: Address): ManyPatch {
  const patches: Partial<Record<Owner, Record<string, unknown>>> = {};
  for (const k of PARAM_NAMES) {
    const owner = PARAMS[k].owner;
    if (owner === 'lab') continue;
    (patches[owner] ??= {})[k] = address[k];
  }
  return patches as ManyPatch;
}

export function openAddress(address: Address): void {
  addressStore().setMany(patchesOf(address));
}
