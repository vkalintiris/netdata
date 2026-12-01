// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it } from 'vitest';
import { rowsSpec } from '../api/parts';
import type { Row } from '../api/wire';
import { RowsStore, resolveRows, rowsStore, useCurrentRow, useHovered, useHoveredRow, useLoadedCount, useLoadedRows } from './rows';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const row = (id: string, resource = 0): Row => ({ id, t: '1', t_source: 'record', resource, scope: 0, level: 'info', fields: [] });
const scope = { name: 's', version: '1', attributes: [] };
const loaded = (...ids: string[]) => ids.map((id) => ({ row: row(id), resource: [['service.name', 'a']] as [string, string][], scope }));

describe('the store of loaded rows', () => {
  it('resolves resources and scopes of an accumulation', () => {
    let acc = rowsSpec.empty({ op: 'rows', query: { after: 0, before: 1, where: [] }, limit: 2, direction: 'backward' });
    acc = rowsSpec.add(acc, {
      rows: [row('1', 1), row('2', 0)],
      resources: [[['service.name', 'a']], [['service.name', 'b']]],
      scopes: [scope],
      status: { complete: true, covered: { after: 0, before: 1 }, settled_before: 0 },
    });
    expect(resolveRows(acc).map((r) => [r.row.id, r.resource[0]![1], r.scope.name])).toEqual([
      ['1', 'b', 's'],
      ['2', 'a', 's'],
    ]);
  });

  it('finds neighbours among the loaded rows, in page order', () => {
    const s = new RowsStore();
    s.publish('q', loaded('a', 'b', 'c'));
    expect([s.neighbour('b', -1), s.neighbour('b', 1), s.neighbour('a', -1), s.neighbour('c', 1), s.neighbour('x', 1)]).toEqual(['a', 'c', null, null, null]);
    s.publish('q', loaded('b', 'c'));
    expect(s.neighbour('b', -1)).toBeNull();
    expect(s.indexOf('c')).toBe(1);
  });
});

describe('the hooks', () => {
  it('re-render a reader of N only when N changes', async () => {
    const renders = { count: 0, all: 0 };
    function CountReader() {
      renders.count++;
      return <span>{useLoadedCount()}</span>;
    }
    function AllReader() {
      renders.all++;
      return <span>{useLoadedRows().rows.length}</span>;
    }
    const el = document.createElement('div');
    const root = createRoot(el);
    await act(async () =>
      root.render(
        <>
          <CountReader />
          <AllReader />
        </>,
      ),
    );
    const before = { ...renders };
    // A new publish with the same N (the list scrolled and swapped a row): only the full reader re-renders.
    await act(async () => rowsStore().publish('q', loaded('a', 'b')));
    await act(async () => rowsStore().publish('q', loaded('b', 'c')));
    expect(renders.count - before.count).toBe(1);
    expect(renders.all - before.all).toBe(2);
    expect(el.textContent).toBe('22');
    await act(async () => root.unmount());
  });

  it('give the current row and its neighbours', async () => {
    let seen: ReturnType<typeof useCurrentRow> | null = null;
    function Reader() {
      seen = useCurrentRow();
      return null;
    }
    const root = createRoot(document.createElement('div'));
    await act(async () => rowsStore().publish('q', loaded('a', 'b', 'c')));
    await act(async () => root.render(<Reader />));
    await act(async () => rowsStore().setCurrent('b'));
    expect(seen).toEqual({ id: 'b', previous: 'a', next: 'c' });
    await act(async () => rowsStore().publish('q', loaded('b', 'c', 'd')));
    expect(seen).toEqual({ id: 'b', previous: null, next: 'c' });
    await act(async () => root.unmount());
  });
});

describe('the hovered row', () => {
  it('re-renders its readers only, not the readers of the rows', async () => {
    const renders = { hover: 0, rows: 0 };
    let hovered: string | null = null;
    function HoverReader() {
      renders.hover++;
      hovered = useHoveredRow()?.row.id ?? null;
      return null;
    }
    function RowsReader() {
      renders.rows++;
      useLoadedRows();
      return null;
    }
    const root = createRoot(document.createElement('div'));
    await act(async () => rowsStore().publish('q', loaded('a', 'b')));
    await act(async () =>
      root.render(
        <>
          <HoverReader />
          <RowsReader />
        </>,
      ),
    );
    const before = { ...renders };
    await act(async () => rowsStore().setHovered('b'));
    await act(async () => rowsStore().setHovered('b'));
    expect(hovered).toBe('b');
    expect(renders.hover - before.hover).toBe(1);
    expect(renders.rows - before.rows).toBe(0);
    await act(async () => rowsStore().setHovered('zz'));
    expect(hovered).toBeNull();
    await act(async () => root.unmount());
  });

  it('carries the id and the time, given or looked up among the loaded rows', async () => {
    let seen: unknown = undefined;
    function Reader() {
      seen = useHovered();
      return null;
    }
    const root = createRoot(document.createElement('div'));
    await act(async () => rowsStore().publish('q', loaded('a', 'b')));
    await act(async () => root.render(<Reader />));
    const tOfB = rowsStore().rowById('b')!.row.t;
    await act(async () => rowsStore().setHovered('b'));
    expect(seen).toEqual({ id: 'b', t: tOfB });
    // A row the store does not hold (the list keeps its own window) is marked by the time the list gives.
    await act(async () => rowsStore().setHovered('far', '1796000000000000000'));
    expect(seen).toEqual({ id: 'far', t: '1796000000000000000' });
    await act(async () => rowsStore().setHovered(null));
    expect(seen).toBeNull();
    await act(async () => root.unmount());
  });
});
