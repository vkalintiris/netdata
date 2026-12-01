// The derived key `level` (design 2.5) and how the page shows it.

import { LEVELS, type Level, type RecognisedLevel } from '../api/wire';

export { LEVELS };

/** OpenTelemetry severity numbers 1 to 24, four per level. */
export function levelOfNumber(n: number): RecognisedLevel | null {
  if (!Number.isInteger(n) || n < 1 || n > 24) return null;
  return LEVELS[Math.floor((n - 1) / 4)]!;
}

const TEXT_TABLE: Record<string, RecognisedLevel> = {
  trace: 'trace',
  verbose: 'trace',
  dbg: 'debug',
  debug: 'debug',
  notice: 'info',
  info: 'info',
  information: 'info',
  informational: 'info',
  warn: 'warn',
  warning: 'warn',
  err: 'error',
  error: 'error',
  crit: 'fatal',
  critical: 'fatal',
  alert: 'fatal',
  emerg: 'fatal',
  fatal: 'fatal',
  panic: 'fatal',
};

/** Case-insensitive; `null` when the text is not in the fixed table. */
export function levelOfText(text: string): RecognisedLevel | null {
  return TEXT_TABLE[text.toLowerCase()] ?? null;
}

/** From the number when it is 1 to 24, else from the text, else `unknown`; `null` with neither. */
export function levelOf(severityNumber: number | undefined, severityText: string | undefined): Level {
  if (severityNumber === undefined && severityText === undefined) return null;
  if (severityNumber !== undefined) {
    const l = levelOfNumber(severityNumber);
    if (l) return l;
  }
  if (severityText !== undefined) {
    const l = levelOfText(severityText);
    if (l) return l;
  }
  return 'unknown';
}

/** The order used by `gt`, `gte`, `lt`, `lte` on `level`; only recognised levels have one. */
export function levelRank(level: Level | string): number | null {
  const i = LEVELS.indexOf(level as RecognisedLevel);
  return i < 0 ? null : i;
}

/** Every value `level` can take, as the wire spells it (`null` is "no severity"). */
export const LEVEL_VALUES: readonly Level[] = [...LEVELS, 'unknown', null];

export interface LevelLook {
  /** Colour is never the only sign: every level has a letter and a name too. */
  letter: string;
  name: string;
  color: string;
}

/** Fixed colours, chosen to read on light and dark backgrounds alike. */
export const LEVEL_LOOK: Record<RecognisedLevel | 'unknown' | 'none', LevelLook> = {
  trace: { letter: 'T', name: 'trace', color: '#8a94a6' },
  debug: { letter: 'D', name: 'debug', color: '#3b82f6' },
  info: { letter: 'I', name: 'info', color: '#16a34a' },
  warn: { letter: 'W', name: 'warn', color: '#d97706' },
  error: { letter: 'E', name: 'error', color: '#dc2626' },
  fatal: { letter: 'F', name: 'fatal', color: '#a21caf' },
  unknown: { letter: '?', name: 'unknown severity', color: '#78716c' },
  none: { letter: '–', name: 'no severity', color: '#a8a29e' },
};

export function lookOf(level: Level): LevelLook {
  return LEVEL_LOOK[level ?? 'none'];
}
