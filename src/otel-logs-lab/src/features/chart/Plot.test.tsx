// @vitest-environment jsdom
// A smoke test of the uPlot glue on a recording 2D context (the DOM emulation has no canvas): the plot is
// made, draws the bars in their series' colours, hatches the part not counted, redraws for a new model and
// is made again for another zone, without throwing.

import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { gridEdges } from './grid';
import { buildModel } from './model';
import { MIN_PX, Plot, type PlotProps } from './Plot';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

// uPlot reads the pixel ratio through `matchMedia` when it is imported; the emulation lacks it.
vi.hoisted(() => {
  globalThis.matchMedia ??= (() => ({ matches: false, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} })) as never;
});

const fills: string[] = [];
const rects: { color: string; h: number }[] = [];
let strokes = 0;

beforeAll(() => {
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (this: HTMLCanvasElement) {
    const state: Record<string | symbol, unknown> = { canvas: this };
    return new Proxy(state, {
      get(t, k) {
        if (k in t) return t[k];
        if (k === 'measureText') return (s: string) => ({ width: s.length * 6 });
        if (k === 'fillRect')
          return (_x: number, _y: number, _w: number, h: number) => {
            fills.push(String(t.fillStyle));
            rects.push({ color: String(t.fillStyle), h });
          };
        if (k === 'stroke') return () => void strokes++;
        return () => undefined;
      },
      set(t, k, v) {
        t[k] = v;
        return true;
      },
    }) as never;
  } as never);
  globalThis.ResizeObserver ??= class {
    observe() {}
    disconnect() {}
    unobserve() {}
  } as never;
});
afterAll(() => {
  vi.restoreAllMocks();
});

describe('Plot', () => {
  it('draws, redraws and is made again for another zone', async () => {
    const window = { after: 0, before: 3600 };
    const edges = gridEdges(window, 600, 0);
    const model = (n: number) =>
      buildModel({
        edges,
        timeline: { step: 600, origin: 0, by: 'level', buckets: [{ start: 3000, end: 3600, count: n, by: [['error', n]] }] },
        by: 'level',
        covered: { after: 1800, before: 3600 },
        settledBefore: 3000,
      });
    const props = (m: ReturnType<typeof model>, zone: 'local' | 'utc'): PlotProps => ({
      model: m,
      window,
      zone,
      width: 600,
      height: 140,
      countedAfter: 1800,
      settledBefore: 3000,
      onZoom: () => {},
      onBar: () => {},
      onHover: () => {},
    });
    const el = document.createElement('div');
    document.body.append(el);
    const root = createRoot(el);
    await act(async () => root.render(<Plot {...props(model(5), 'local')} />));
    expect(fills).toContain('#dc2626');
    const before = strokes;
    await act(async () => root.render(<Plot {...props(model(7), 'local')} />));
    await act(async () => root.render(<Plot {...props(model(7), 'utc')} />));
    expect(strokes).toBeGreaterThan(before);
    expect(el.querySelectorAll('.uplot')).toHaveLength(1);
    await act(async () => root.unmount());
  });

  it('draws a bar that is not zero at least two pixels high', async () => {
    const window = { after: 0, before: 1200 };
    const m = buildModel({
      edges: gridEdges(window, 600, 0),
      timeline: { step: 600, origin: 0, by: 'level', buckets: [{ start: 0, end: 600, count: 1, by: [['warn', 1]] }, { start: 600, end: 1200, count: 100_000, by: [['info', 100_000]] }] },
      by: 'level',
      covered: window,
      settledBefore: null,
    });
    const el = document.createElement('div');
    document.body.append(el);
    const root = createRoot(el);
    rects.length = 0;
    await act(async () =>
      root.render(<Plot model={m} window={window} zone="utc" width={600} height={140} countedAfter={0} settledBefore={null} onZoom={() => {}} onBar={() => {}} onHover={() => {}} />),
    );
    const warn = rects.filter((r) => r.color === '#d97706');
    expect(warn.length).toBeGreaterThan(0);
    expect(warn.every((r) => r.h >= MIN_PX)).toBe(true);
    await act(async () => root.unmount());
  });
});
