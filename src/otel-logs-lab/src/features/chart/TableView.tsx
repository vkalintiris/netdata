// The chart's numbers as a table (design 3.3), and as CSV. It is also the chart's accessible form: every
// number is here, and each bar can open the list from the keyboard. Numbers are plain digits, to be copied.

import { Dialog, DialogClose, DialogContent, DialogTrigger } from '../../components/ui/Dialog';
import type { Window } from '../../api/wire';
import type { Zone } from '../../lib/time';
import { useState } from 'react';
import { barSizeWords, csvFileName, tableHeader, tableRows, tableSizes, toCsv, type TableSize } from './csv';
import type { Edge } from './grid';
import type { ChartModel } from './model';

function download(text: string, name: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: 'text/csv;charset=utf-8' }));
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 0);
}

export function TableView({
  model,
  zone,
  window,
  by,
  onRow,
}: {
  model: ChartModel;
  zone: Zone;
  window: Window;
  by: string | undefined;
  /** Opens the list at a row's span of time. */
  onRow(span: Edge): void;
}) {
  const [chosen, setSize] = useState<TableSize>('bars');
  const sizes = tableSizes(model, zone);
  // A size that no longer fits (another range or zone) falls back to the bars as charted.
  const size = sizes.includes(chosen) ? chosen : 'bars';
  const header = tableHeader(model);
  const rows = tableRows(model, zone, size);
  const withSeries = header.length > 6;
  const sizeWords = (z: TableSize) => (z === 'bars' ? `${barSizeWords(model)} (as charted)` : z === 'hour' ? 'per hour' : 'per day');
  return (
    <Dialog>
      <DialogTrigger className="rounded border border-line px-2 py-0.5 text-xs">Table</DialogTrigger>
      <DialogContent title="Matches over time" size="wide">
        <div className="mb-2 flex items-center gap-2 text-xs">
          {sizes.length > 1 ? (
            <div className="flex overflow-hidden rounded border border-line" role="group" aria-label="Rows" data-testid="table-size">
              {sizes.map((z) => (
                <button key={z} type="button" aria-pressed={size === z} className={`px-2 py-0.5 ${size === z ? 'bg-accent text-accent-fg' : ''}`} onClick={() => setSize(z)}>
                  {sizeWords(z)}
                </button>
              ))}
            </div>
          ) : null}
          <button type="button" className="rounded border border-line px-2 py-0.5" onClick={() => download(toCsv(model, zone, size), csvFileName(window, by, size))}>
            Download CSV
          </button>
          <span className="text-muted">blank cells: not counted yet</span>
        </div>
        <table className="w-full text-xs tabular-nums" data-testid="chart-table">
          <thead>
            <tr className="text-left">
              {header.map((h, i) => (
                <th key={i} scope="col" className="border-b border-line px-1 font-semibold">
                  {h}
                </th>
              ))}
              <th className="border-b border-line px-1">
                <span className="sr-only">Open the list</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r, i) => (
              <tr key={i} className="odd:bg-bg">
                <td className="whitespace-nowrap px-1">{r.start}</td>
                <td className="whitespace-nowrap px-1">{r.end}</td>
                <td className="px-1 text-right">{r.count === null ? '' : String(r.count)}</td>
                {withSeries ? r.values.map((v, j) => <td key={j} className="px-1 text-right">{v === null ? '' : String(v)}</td>) : null}
                <td className="px-1">{r.partial ? 'partial' : ''}</td>
                <td className="px-1">{r.counted}</td>
                <td className="px-1">{r.growing ? 'may still grow' : ''}</td>
                <td className="px-1">
                  <DialogClose asChild>
                    <button type="button" className="rounded border border-line px-1" aria-label={`Open the list at ${r.start} to ${r.end}`} onClick={() => onRow(r.span)}>
                      list
                    </button>
                  </DialogClose>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </DialogContent>
    </Dialog>
  );
}
