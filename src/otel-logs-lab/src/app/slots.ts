// How features fill the frame without editing shared files: each feature directory
// `src/features/<name>/index.ts(x)` exports `slots`, and the frame finds them at build time.

import type { ComponentType } from 'react';

/** The regions of the page (design 3), top to bottom; `services` replaces chart, fields, list and record when `main=services`. */
export const SLOT_NAMES = ['bar', 'query', 'chart', 'fields', 'list', 'record', 'services'] as const;
export type SlotName = (typeof SLOT_NAMES)[number];

export interface SlotContribution {
  slot: SlotName;
  /** Several features may share a slot (time, live and download in the bar): lower comes first. */
  order: number;
  Component: ComponentType;
}

export interface FeatureModule {
  slots?: SlotContribution[];
}

const modules = import.meta.glob<FeatureModule>('../features/*/index.{ts,tsx}', { eager: true });

/** Contributions per slot, in order. */
export function contributions(): Record<SlotName, SlotContribution[]> {
  const out = Object.fromEntries(SLOT_NAMES.map((s) => [s, [] as SlotContribution[]])) as Record<SlotName, SlotContribution[]>;
  for (const mod of Object.values(modules)) for (const c of mod.slots ?? []) out[c.slot].push(c);
  for (const s of SLOT_NAMES) out[s].sort((a, b) => a.order - b.order);
  return out;
}
