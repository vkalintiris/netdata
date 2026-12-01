// The two file formats of the download (design 3.11): NDJSON, one OTLP-shaped JSON object per line with its
// resource and scope; and CSV (RFC 4180) with chosen columns. Pure, so that escaping and shape are tested
// apart from the network and the disk.

import { parseNanos, type Row } from '../../api/wire';
import { shortName } from '../../lib/fieldpath';
import { formatNanos } from '../../lib/time';
import type { LoadedRow } from '../../state/rows';
import { otlpOf } from './otlp';

export type Format = 'ndjson' | 'csv';

// ---------------------------------------------------------------------------
// NDJSON

export function ndjsonLine(lr: LoadedRow): string {
  return `${JSON.stringify(otlpOf(lr.row, lr.resource, lr.scope))}\n`;
}

// ---------------------------------------------------------------------------
// CSV

/** A field quoted when it holds a quote, a comma, a line break or edge spaces; quotes are doubled. */
export function csvField(value: string): string {
  return /[",\r\n]|^\s|\s$/.test(value) ? `"${value.replaceAll('"', '""')}"` : value;
}

export function csvLine(values: readonly string[]): string {
  return `${values.map(csvField).join(',')}\r\n`;
}

/** The fixed columns, then the list's columns by path. */
export const FIXED_COLUMNS = ['time', 'level', 'service', 'message'] as const;
export type FixedColumn = (typeof FIXED_COLUMNS)[number];
export type Column = FixedColumn | { path: string };

export function columnTitle(c: Column): string {
  if (typeof c !== 'string') return c.path;
  return c === 'time' ? 'time (UTC)' : c;
}

/** The values a record has for a path; empty when it has none. */
export function valuesAt(lr: LoadedRow, path: string): string[] {
  const { row, resource, scope } = lr;
  const one = (v: string | number | undefined | null) => (v === undefined || v === null || v === '' ? [] : [String(v)]);
  switch (path) {
    case 'level':
      return one(row.level);
    case 'severity_text':
      return one(row.severity_text);
    case 'severity_number':
      return one(row.severity_number);
    case 'event_name':
      return one(row.event_name);
    case 'trace_id':
      return one(row.trace_id);
    case 'span_id':
      return one(row.span_id);
    case 'body':
      return row.body === undefined ? [] : [row.body];
    case 'scope.name':
      return one(scope.name);
    case 'scope.version':
      return one(scope.version);
  }
  if (path.startsWith('resource.attributes.')) {
    const k = path.slice('resource.attributes.'.length);
    return resource.filter((p) => p[0] === k).map((p) => p[1]);
  }
  if (path.startsWith('scope.attributes.')) {
    const k = path.slice('scope.attributes.'.length);
    return scope.attributes.filter((p) => p[0] === k).map((p) => p[1]);
  }
  return row.fields.filter((p) => p[0] === path).map((p) => p[1]);
}

/** One value as it is; several as a JSON array, so that a value holding a separator stays readable. */
function cell(values: readonly string[]): string {
  if (values.length === 0) return '';
  return values.length === 1 ? values[0]! : JSON.stringify(values);
}

/** The text message, or for a record without one its pairs: the body's leaves, then the attributes. */
export function messageOf(row: Row): string {
  if (row.body !== undefined && row.body !== '') return row.body;
  const parts: string[] = [];
  for (const [k, v] of row.fields) if (k.startsWith('body.')) parts.push(`${shortName(k)}=${v}`);
  for (const [k, v] of row.fields) if (k.startsWith('attributes.')) parts.push(`${shortName(k)}=${v}`);
  return parts.join(' ');
}

export function csvValues(lr: LoadedRow, columns: readonly Column[]): string[] {
  return columns.map((c) => {
    switch (c) {
      case 'time':
        return formatNanos(parseNanos(lr.row.t), 'utc', { precision: 'ns' });
      case 'level':
        return lr.row.level ?? '';
      case 'service':
        return cell(valuesAt(lr, 'resource.attributes.service.name'));
      case 'message':
        return messageOf(lr.row);
      default:
        return cell(valuesAt(lr, c.path));
    }
  });
}

export function csvHeader(columns: readonly Column[]): string {
  return csvLine(columns.map(columnTitle));
}

export function csvRow(lr: LoadedRow, columns: readonly Column[]): string {
  return csvLine(csvValues(lr, columns));
}

/** The text of one record in the chosen format. */
export function encodeRow(lr: LoadedRow, format: Format, columns: readonly Column[]): string {
  return format === 'ndjson' ? ndjsonLine(lr) : csvRow(lr, columns);
}

export function fileName(format: Format, after: number, before: number): string {
  return `otel-logs-${after}-${before}.${format}`;
}

export const MIME: Record<Format, string> = { ndjson: 'application/x-ndjson', csv: 'text/csv' };
