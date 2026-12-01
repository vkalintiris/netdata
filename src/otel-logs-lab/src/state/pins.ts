// The pinned fields (design 3.4): the defaults stand until the user pins or unpins a field. One rule for the
// fields panel's button and the shared value menu: pinning while the defaults stand keeps only the defaults
// the range has, so that absent defaults do not turn into the user's own pins.

import { useCallback } from 'react';
import { PINNED_DEFAULT } from './address';
import { useFieldNames } from './fieldnames';
import { rowsStore, type LoadedRow } from './rows';
import { addressStore } from './store';

/** Always shown among the default pins; the others only when the range has them. */
export const ALWAYS_PINNED: readonly string[] = ['level', 'resource.attributes.service.name'];

export function isDefaultPins(pin: readonly string[]): boolean {
  return pin.length === PINNED_DEFAULT.length && pin.every((p, i) => p === PINNED_DEFAULT[i]);
}

export interface Pins {
  /** Shown in the pinned section. */
  shown: string[];
  /** The user's pins that the range does not have. */
  absent: string[];
  /** The user pinned nothing: the defaults stand. */
  isDefault: boolean;
}

/** With the defaults, a default the range lacks is left out silently; a user's pin it lacks is absent. */
export function pinsOf(pin: readonly string[], present: (path: string) => boolean): Pins {
  const isDefault = isDefaultPins(pin);
  const shown: string[] = [];
  const absent: string[] = [];
  for (const p of pin) {
    if (ALWAYS_PINNED.includes(p) || present(p)) shown.push(p);
    else if (!isDefault) absent.push(p);
  }
  return { shown, absent, isDefault };
}

/** The pin list after pinning or unpinning `path`. */
export function togglePin(pin: readonly string[], present: (path: string) => boolean, path: string): string[] {
  if (pin.includes(path)) return pin.filter((p) => p !== path);
  const base = isDefaultPins(pin) ? pinsOf(pin, present).shown : pin;
  return [...base, path];
}

/** Every path a loaded row carries a value for, each once (the fields panel's rule). */
export function rowPaths(lr: LoadedRow): Set<string> {
  const out = new Set<string>();
  const r = lr.row;
  if (r.level !== null) out.add('level');
  if (r.severity_text !== undefined) out.add('severity_text');
  if (r.severity_number !== undefined) out.add('severity_number');
  if (r.event_name !== undefined) out.add('event_name');
  if (r.trace_id !== undefined) out.add('trace_id');
  if (r.span_id !== undefined) out.add('span_id');
  if (r.body !== undefined) out.add('body');
  for (const [k] of r.fields) out.add(k);
  for (const [k] of lr.resource) out.add(`resource.attributes.${k}`);
  if (lr.scope.name !== '') out.add('scope.name');
  if (lr.scope.version !== '') out.add('scope.version');
  for (const [k] of lr.scope.attributes) out.add(`scope.attributes.${k}`);
  return out;
}

/** Pins or unpins a field by the shared rule; presence from the field names (if asked) and the loaded rows. */
export function usePinToggle(): (path: string) => void {
  const names = useFieldNames(false).names;
  return useCallback(
    (path: string) => {
      const named = new Set(names.map((n) => n.key));
      const rows = rowsStore().get().rows;
      const loaded = new Set<string>();
      for (const r of rows) for (const p of rowPaths(r)) loaded.add(p);
      const present = (p: string) => named.has(p) || loaded.has(p);
      const pin = addressStore().get().address.pin;
      addressStore().set('fields', { pin: togglePin(pin, present, path) });
    },
    [names],
  );
}
