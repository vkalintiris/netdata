// The two file formats of the download (design 3.11): NDJSON, one OTLP-shaped JSON object per line with its
// resource and scope; and CSV (RFC 4180) with chosen columns. Pure, so that escaping and shape are tested
// apart from the network and the disk.

import { parseNanos } from '../../api/wire';
import { guardFormula } from '../../lib/csv';
import { otlpOf } from '../../lib/otlp';
import { messageText, SERVICE_KEY, valuesAt } from '../../lib/row';
import { formatNanos } from '../../lib/time';
import type { LoadedRow } from '../../state/rows';

export type Format = 'ndjson' | 'csv';

// ---------------------------------------------------------------------------
// NDJSON

export function ndjsonLine(lr: LoadedRow): string {
  return `${JSON.stringify(otlpOf(lr.row, lr.resource, lr.scope))}\n`;
}

// ---------------------------------------------------------------------------
// CSV

/**
 * A field quoted when it holds a quote, a comma, a line break or edge spaces; quotes are doubled. Unless
 * `exact`, a value that a spreadsheet would run as a formula gets a leading apostrophe (`guardFormula`).
 */
export function csvField(value: string, exact = false): string {
  const v = exact ? value : guardFormula(value);
  return /[",\r\n]|^\s|\s$/.test(v) ? `"${v.replaceAll('"', '""')}"` : v;
}

export function csvLine(values: readonly string[], exact = false): string {
  return `${values.map((v) => csvField(v, exact)).join(',')}\r\n`;
}

/** The fixed columns, then the list's columns by path. */
export const FIXED_COLUMNS = ['time', 'level', 'service', 'message'] as const;
export type FixedColumn = (typeof FIXED_COLUMNS)[number];
export type Column = FixedColumn | { path: string };

export function columnTitle(c: Column): string {
  if (typeof c !== 'string') return c.path;
  return c === 'time' ? 'time (UTC)' : c;
}

/** One value as it is; several as a JSON array, so that a value holding a separator stays readable. */
function cell(values: readonly string[]): string {
  if (values.length === 0) return '';
  return values.length === 1 ? values[0]! : JSON.stringify(values);
}

/** RFC 3339 in UTC with nanoseconds, the zone written (`Z`), so that no reader has to guess it. */
export function timeCell(t: string): string {
  return `${formatNanos(parseNanos(t), 'utc', { precision: 'ns' }).replace(' ', 'T')}Z`;
}

export function csvValues(lr: LoadedRow, columns: readonly Column[]): string[] {
  return columns.map((c) => {
    switch (c) {
      case 'time':
        return timeCell(lr.row.t);
      case 'level':
        return lr.row.level ?? '';
      case 'service':
        return cell(valuesAt(lr, SERVICE_KEY));
      case 'message':
        return messageText(lr.row);
      default:
        return cell(valuesAt(lr, c.path));
    }
  });
}

/** The header line. Always guarded: the choice of exact values is about values, and a title is a field's name. */
export function csvHeader(columns: readonly Column[]): string {
  return csvLine(columns.map(columnTitle));
}

export function csvRow(lr: LoadedRow, columns: readonly Column[], exact = false): string {
  return csvLine(csvValues(lr, columns), exact);
}

/** The text of one record in the chosen format; `exact` is for CSV (NDJSON is always exact). */
export function encodeRow(lr: LoadedRow, format: Format, columns: readonly Column[], exact = false): string {
  return format === 'ndjson' ? ndjsonLine(lr) : csvRow(lr, columns, exact);
}

/** The window in UTC, readable, without colons ("otel-logs-2026-10-27T00-00-00Z-to-2026-10-28T00-00-00Z.csv"). */
export function fileName(format: Format, after: number, before: number): string {
  const at = (s: number) => new Date(s * 1000).toISOString().slice(0, 19).replace(/:/g, '-') + 'Z';
  return `otel-logs-${at(after)}-to-${at(before)}.${format}`;
}

export const MIME: Record<Format, string> = { ndjson: 'application/x-ndjson', csv: 'text/csv' };
