// The uPlot glue: axes, cursor and drag selection come from uPlot; the bars, the hatched part not yet
// counted, the "may still grow" band and the marked instant are drawn in one hook from the model, so that
// bars keep their true widths (partial first and last bars, 23- and 25-hour days). Everything to decide is
// in the pure modules; this file only draws and reports pointer events.

import { useEffect, useLayoutEffect, useRef } from 'react';
import uPlot from 'uplot';
import 'uplot/dist/uPlot.min.css';
import type { Window } from '../../api/wire';
import type { Zone } from '../../lib/time';
import { edgeAt } from './grid';
import { useMarkedInstant } from './marker';
import { axisLabels } from './words';
import type { ChartModel } from './model';

export interface PlotProps {
  model: ChartModel;
  window: Window;
  zone: Zone;
  width: number;
  height: number;
  /** The older edge of the counted part; the window before it is hatched. `null`: nothing counted. */
  countedAfter: number | null;
  settledBefore: number | null;
  onZoom(a: number, b: number): void;
  onBar(index: number): void;
  onHover(h: { index: number; left: number } | null): void;
}

interface Live extends PlotProps {
  marked: number | null;
}

/** The least height of a bar that is not zero, in CSS pixels. */
export const MIN_PX = 2;

function css(name: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || '#888';
}

function yMax(m: ChartModel): number {
  let max = 0;
  for (const b of m.bars) {
    max = Math.max(max, b.count);
    if (!m.partition) for (const v of b.values) max = Math.max(max, v);
  }
  return max;
}

function compact(n: number): string {
  if (n >= 1e6) return `${+(n / 1e6).toFixed(1)}M`;
  if (n >= 1e4) return `${+(n / 1e3).toFixed(0)}k`;
  return String(n);
}

/** Words on the plot, on a backing of the page's colour so that bars and hatching under them do not hide them. */
function label(ctx: CanvasRenderingContext2D, text: string, x: number, y: number, baseline: 'top' | 'bottom', font: string, color: string): void {
  ctx.font = font;
  ctx.textBaseline = baseline;
  // uPlot leaves the alignment of its last axis label on the context.
  ctx.textAlign = 'left';
  const w = ctx.measureText(text).width;
  const h = parseFloat(font) * 1.3;
  ctx.globalAlpha = 0.85;
  ctx.fillStyle = css('--lab-bg');
  ctx.fillRect(x - 2, baseline === 'top' ? y - 1 : y - h + 1, w + 4, h);
  ctx.globalAlpha = 1;
  ctx.fillStyle = color;
  ctx.fillText(text, x, y);
}

function draw(u: uPlot, p: Live): void {
  const { ctx } = u;
  const { left, top, width, height } = u.bbox;
  const dpr = uPlot.pxRatio;
  const x = (t: number) => u.valToPos(t, 'x', true);
  const y = (v: number) => u.valToPos(v, 'y', true);
  const bottom = top + height;
  const muted = css('--lab-muted');
  const fg = css('--lab-fg');
  const accent = css('--lab-accent');
  const font = `${Math.round(10 * dpr)}px ui-sans-serif, system-ui, sans-serif`;

  ctx.save();
  ctx.beginPath();
  ctx.rect(left, top, width, height);
  ctx.clip();

  // Newer than settled_before: a tinted band, before the bars so that they stay readable.
  if (p.settledBefore !== null && p.settledBefore < p.window.before) {
    const x0 = x(Math.max(p.settledBefore, p.window.after));
    const x1 = x(p.window.before);
    ctx.globalAlpha = 0.08;
    ctx.fillStyle = accent;
    ctx.fillRect(x0, top, x1 - x0, height);
    ctx.globalAlpha = 1;
    ctx.setLineDash([3 * dpr, 3 * dpr]);
    ctx.strokeStyle = accent;
    ctx.beginPath();
    ctx.moveTo(x0, top);
    ctx.lineTo(x0, bottom);
    ctx.stroke();
    ctx.setLineDash([]);
  }

  const m = p.model;
  for (const b of m.bars) {
    const x0 = x(b.start);
    const x1 = x(b.end);
    const w = x1 - x0;
    const gap = w > 4 * dpr ? Math.max(dpr, w * 0.15) : 0;
    const bx = x0 + gap / 2;
    const bw = Math.max(dpr, w - gap);
    ctx.globalAlpha = b.partial ? 0.5 : 1;
    const tiny = b.count > 0 && bottom - y(b.count) < MIN_PX * dpr;
    if (tiny) {
      // A bar that is not zero stays visible: at least two pixels, in its largest series' colour.
      const big = b.values.reduce((best, v, i) => (v > (b.values[best] ?? 0) ? i : best), 0);
      ctx.fillStyle = m.partition ? m.series[big]!.color : muted;
      ctx.fillRect(bx, bottom - MIN_PX * dpr, bw, MIN_PX * dpr);
    } else if (m.partition) {
      let acc = 0;
      b.values.forEach((v, i) => {
        if (v <= 0) return;
        ctx.fillStyle = m.series[i]!.color;
        const yTop = y(acc + v);
        ctx.fillRect(bx, yTop, bw, y(acc) - yTop);
        acc += v;
      });
    } else {
      // Not a partition: the total as a neutral bar, the series as lines over it.
      ctx.fillStyle = muted;
      ctx.globalAlpha = b.partial ? 0.15 : 0.3;
      const yTop = y(b.count);
      ctx.fillRect(bx, yTop, bw, bottom - yTop);
    }
    ctx.globalAlpha = 1;
    if (b.partial && b.count > 0 && !tiny) {
      // Partial is also drawn as a dashed outline, not only by a lighter colour.
      ctx.setLineDash([2 * dpr, 2 * dpr]);
      ctx.strokeStyle = fg;
      ctx.lineWidth = dpr;
      const yTop = y(b.count);
      ctx.strokeRect(bx, yTop, bw, bottom - yTop);
      ctx.setLineDash([]);
    }
  }
  if (!m.partition) {
    ctx.lineWidth = 2 * dpr;
    m.series.forEach((s, i) => {
      ctx.strokeStyle = s.color;
      ctx.beginPath();
      m.bars.forEach((b, j) => {
        const yy = y(b.values[i]!);
        if (j === 0) ctx.moveTo(x(b.start), yy);
        else ctx.lineTo(x(b.start), yy);
        ctx.lineTo(x(b.end), yy);
      });
      ctx.stroke();
    });
  }

  // The band's words go over the bars, on the page's colour, so that tall bars do not hide them.
  if (p.settledBefore !== null && p.settledBefore < p.window.before) {
    const x0 = x(Math.max(p.settledBefore, p.window.after));
    if (x(p.window.before) - x0 > 80 * dpr) label(ctx, 'may still grow', x0 + 4 * dpr, top + 2 * dpr, 'top', font, muted);
  }

  // The part of the range not yet counted: hatched.
  const edge = p.countedAfter ?? p.window.before;
  if (edge > p.window.after) {
    const x0 = x(p.window.after);
    const x1 = x(edge);
    ctx.save();
    ctx.beginPath();
    ctx.rect(x0, top, x1 - x0, height);
    ctx.clip();
    ctx.strokeStyle = muted;
    ctx.globalAlpha = 0.45;
    ctx.lineWidth = dpr;
    const step = 7 * dpr;
    ctx.beginPath();
    for (let s = x0 - height; s < x1; s += step) {
      ctx.moveTo(s, bottom);
      ctx.lineTo(s + height, top);
    }
    ctx.stroke();
    ctx.restore();
    if (x1 - x0 > 90 * dpr) label(ctx, 'not counted yet', x0 + 4 * dpr, bottom - 2 * dpr, 'bottom', font, muted);
  }

  if (p.marked !== null && p.marked >= p.window.after && p.marked < p.window.before) {
    const xm = x(p.marked);
    ctx.strokeStyle = accent;
    ctx.lineWidth = 2 * dpr;
    ctx.beginPath();
    ctx.moveTo(xm, top);
    ctx.lineTo(xm, bottom);
    ctx.stroke();
  }
  ctx.restore();
}

function dataOf(p: PlotProps): uPlot.AlignedData {
  const xs = p.model.bars.map((b) => b.start);
  const ys = p.model.bars.map((b) => b.count);
  if (xs.length === 0 || xs.at(-1)! < p.window.before) {
    xs.push(p.window.before);
    ys.push(0);
  }
  return [xs, ys];
}

export function Plot(props: PlotProps) {
  const marked = useMarkedInstant();
  const host = useRef<HTMLDivElement | null>(null);
  const plot = useRef<uPlot | null>(null);
  const live = useRef<Live>({ ...props, marked });

  useLayoutEffect(() => {
    live.current = { ...props, marked };
  });
  // Redrawn only when what is drawn changes, not on every hover.
  const { model, window: w, countedAfter, settledBefore } = props;
  useLayoutEffect(() => {
    plot.current?.setData(dataOf(live.current), true);
  }, [model, w.after, w.before, countedAfter, settledBefore, marked]);

  // A new plot per zone: uPlot reads the zone of its time axis only when created.
  const { zone } = props;
  useEffect(() => {
    const el = host.current;
    if (!el) return;
    const p = live.current;
    const axis = (extra: Partial<uPlot.Axis>): uPlot.Axis => ({
      stroke: () => css('--lab-muted'),
      grid: { stroke: () => css('--lab-line'), width: 1 },
      ticks: { stroke: () => css('--lab-line'), width: 1 },
      font: '11px ui-sans-serif, system-ui, sans-serif',
      ...extra,
    });
    let suppressClick = false;
    const opts: uPlot.Options = {
      width: Math.max(50, p.width),
      height: p.height,
      ...(zone === 'utc' ? { tzDate: (ts: number) => uPlot.tzDate(new Date(ts * 1000), 'Etc/UTC') } : {}),
      legend: { show: false },
      cursor: { drag: { x: true, y: false, setScale: false }, points: { show: false }, y: false },
      scales: {
        x: { time: true, range: () => [live.current.window.after, live.current.window.before] },
        y: { range: () => [0, Math.max(1, yMax(live.current.model) * 1.08)] },
      },
      axes: [axis({ values: (_u, splits, _i, _space, incr) => axisLabels(splits, incr, zone) }), axis({ size: 44, values: (_u, splits) => splits.map(compact) })],
      series: [{}, { paths: () => null, points: { show: false } }],
      hooks: {
        draw: [(u) => draw(u, live.current)],
        setSelect: [
          (u) => {
            const { left, width } = u.select;
            if (width > 3) {
              suppressClick = true;
              live.current.onZoom(u.posToVal(left, 'x'), u.posToVal(left + width, 'x'));
            }
            u.setSelect({ left: 0, top: 0, width: 0, height: 0 }, false);
          },
        ],
        setCursor: [
          (u) => {
            const l = u.cursor.left;
            if (l === undefined || l < 0) return live.current.onHover(null);
            const i = edgeAt(live.current.model.bars, u.posToVal(l, 'x'));
            live.current.onHover(i === null ? null : { index: i, left: l });
          },
        ],
      },
    };
    const u = new uPlot(opts, dataOf(p), el);
    plot.current = u;
    const onClick = (e: MouseEvent) => {
      if (suppressClick) {
        suppressClick = false;
        return;
      }
      const i = edgeAt(live.current.model.bars, u.posToVal(e.offsetX, 'x'));
      if (i !== null) live.current.onBar(i);
    };
    // A drag released outside the plot sends it no click, so the flag would swallow the next real one.
    const onDown = () => {
      suppressClick = false;
    };
    u.over.addEventListener('mousedown', onDown);
    u.over.addEventListener('click', onClick);
    u.over.style.cursor = 'pointer';
    // The theme switch changes the CSS variables the drawing reads.
    const themes = new MutationObserver(() => u.redraw(false, true));
    themes.observe(document.documentElement, { attributes: true, attributeFilter: ['class'] });
    return () => {
      themes.disconnect();
      u.over.removeEventListener('mousedown', onDown);
      u.over.removeEventListener('click', onClick);
      u.destroy();
      plot.current = null;
    };
  }, [zone]);

  const { width, height } = props;
  useEffect(() => {
    plot.current?.setSize({ width: Math.max(50, width), height });
  }, [width, height]);

  return <div ref={host} aria-hidden data-testid="chart-plot" />;
}
