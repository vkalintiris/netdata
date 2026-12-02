// The list (design 3.5): lines or a table, newest or oldest first, a virtual list of rows of varying height
// that loads at both ends by row identity and holds at most 5,000 rows; the place in the address; the line
// of a rare search; a click opens the record, a drag selects, a copy copies whole rows; the value menu on
// every value; the keyboard.

import { defaultRangeExtractor, useVirtualizer, type Virtualizer, type VirtualizerOptions } from '@tanstack/react-virtual';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ClipboardEvent, type KeyboardEvent, type MouseEvent } from 'react';
import type { RowsAcc } from '../../api/parts';
import type { PartsView } from '../../api/useParts';
import { parseNanos } from '../../api/wire';
import { ValueMenu } from '../../components/ValueMenu';
import { formatNanos, precisionAmong, zoneLabel, type Zone } from '../../lib/time';
import { mergeIssues } from '../../api/parts';
import { plural, scopedIssueLines } from '../../lib/coverage';
import { SERVICE_KEY, rowText, valuesOrNone, type CopyShape } from '../../lib/row';
import { goToTimeAsHistoryStep, openListAt, openRecord, searchAllFields } from '../../state/actions';
import { paramEquals } from '../../state/address';
import { useShortcuts, type Shortcut } from '../../state/keys';
import { announce } from '../../state/announce';
import { rowsStore, type LoadedRow } from '../../state/rows';
import { addressStore, useAddressParams, useAddressState } from '../../state/store';
import { useDensity } from '../page';
import { listHandle, useTopLine, type TopLine } from './controller';
import { LineRow, TableHeader, TableRow } from './Rows';
import { isAtRest } from './session';
import { highlightOf } from './text';
import { useListSession } from './useListSession';
import { formatAnchor, markerIndex, parseAnchor, precisionOf, type Start } from './anchor';
import { edgeWords, instant, outsideWords, type EdgeWords } from './words';
import { widenedRange } from '../time/parse';
import type { Side } from './window';

/** Columns of the table until the user chooses some. */
export const DEFAULT_COLS = ['level', SERVICE_KEY, 'body'];

const ROW_PX = 24;
const COMPACT_ROW_PX = 18;

/** The list's keys, for the page's sheet of shortcuts. */
const LIST_KEYS: readonly Shortcut[] = [
  { keys: ['ArrowDown', 'ArrowUp'], label: 'Move the cursor through the rows', scope: 'list' },
  { keys: ['PageDown', 'PageUp'], label: 'Move the cursor by a screen', scope: 'list' },
  { keys: ['Home', 'End'], label: 'First or last loaded row', scope: 'list' },
  { keys: ['Enter'], label: 'Open the record of the cursor’s row', scope: 'list' },
  { keys: ['ArrowRight', 'ArrowLeft'], label: 'Move across the values of the cursor’s row', scope: 'list' },
  { keys: ['Shift+F10', 'ContextMenu'], label: 'Open the menu of the outlined value', scope: 'list' },
  { keys: ['Ctrl+C'], label: 'Copy the selected rows, or the cursor’s row', scope: 'list' },
];
const HEADER_PX = 28;
/** Rows from an end at which the next page is asked. */
const PREFETCH = 120;
/** A rough width of a character of the list's font, for how much of a message to draw. */
const CHAR_PX = 7.2;
/** Time, level and service before the message. */
const FIXED_PX = 400;
const ANCHOR_DELAY_MS = 400;

type VirtualOverrides = Partial<VirtualizerOptions<HTMLDivElement, Element>>;

function useWrap(): [boolean, (v: boolean) => void] {
  const [wrap, setWrap] = useState(() => {
    try {
      return localStorage.getItem('otel-logs-lab.list.wrap') === '1';
    } catch {
      return false;
    }
  });
  const set = useCallback((v: boolean) => {
    setWrap(v);
    try {
      localStorage.setItem('otel-logs-lab.list.wrap', v ? '1' : '0');
    } catch {
      // A per-viewer convenience: without storage it lasts until the page closes.
    }
  }, []);
  return [wrap, set];
}

function useWidth(el: HTMLElement | null): number {
  const [width, setWidth] = useState(1000);
  useEffect(() => {
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => setWidth(el.clientWidth || 1000));
    ro.observe(el);
    return () => ro.disconnect();
  }, [el]);
  return width;
}

interface MenuTarget {
  key: string;
  value: string | null;
  x: number;
  y: number;
}

function rowIdOf(node: Node | null): string | null {
  const el = node instanceof Element ? node : node?.parentElement;
  return el?.closest<HTMLElement>('[data-row-id]')?.dataset.rowId ?? null;
}

/**
 * A line at an end of the list: always there and one line high, so that what it says never moves the rows.
 * Not a live region: it changes every few seconds while live (README, "The page's live region").
 */
function EdgeLine({ side, state, line }: { side: Side; state: string; line: TopLine | null }) {
  return (
    <div
      className={`flex h-7 shrink-0 items-center gap-2 overflow-hidden whitespace-nowrap border-line px-3 text-xs ${side === 'top' ? 'border-b' : 'border-t'} ${line?.failed ? 'text-red-700 dark:text-red-300' : 'text-muted'}`}
      data-testid={`list-edge-${side}`}
      data-state={state}
    >
      <span className="min-w-0 truncate" title={line?.text}>
        {line?.text ?? ''}
      </span>
      {line?.action ? (
        <button type="button" className="shrink-0 rounded border border-line px-1.5 leading-4 text-fg" onClick={line.action.run}>
          {line.action.label}
        </button>
      ) : null}
    </div>
  );
}

/** A feeder's words as a line, with its action bound to the feeder. */
function lineOf(words: EdgeWords | null, view: PartsView<RowsAcc>): TopLine | null {
  if (!words) return null;
  const action =
    words.action === 'stop'
      ? { label: 'Stop', run: view.stop }
      : words.action === 'continue'
        ? { label: 'Continue', run: view.continue }
        : words.action === 'retry'
          ? { label: 'Retry', run: view.retry }
          : undefined;
  return action ? { text: words.words, failed: words.failed, action } : { text: words.words, failed: words.failed };
}

/** The thin line where the asked time lies: not a row (not selectable, not counted, not copied). */
function TimeMarker({ text, title }: { text: string; title: string }) {
  return (
    <div className="flex select-none items-center gap-2 px-2 py-0.5 text-[11px] text-accent" data-testid="time-marker" title={title}>
      <span aria-hidden className="h-px flex-1 bg-accent/60" />
      <span>{text}</span>
      <span aria-hidden className="h-px flex-1 bg-accent/60" />
    </div>
  );
}

/** The marker of a list opened at a time, and the row index it goes before (`rows.length`: after the last). */
/** "Widen the range to include it": the place dropped by time, as "Go to time" widens to an instant. */
function WidenToInclude({ ns }: { ns: bigint }) {
  const { address, window: w } = useAddressState();
  const widened = widenedRange(address.range, w, ns, addressStore().now());
  if (widened === null || paramEquals('range', widened, address.range)) return null;
  return (
    <button type="button" className="rounded border border-amber-400 px-1.5" onClick={() => goToTimeAsHistoryStep(widened, `t:${ns}`)}>
      Widen the range to include it
    </button>
  );
}

function timeMarker(start: Start, rows: readonly LoadedRow[], order: 'newest' | 'oldest', zone: Zone): { index: number; text: string; title: string } | null {
  if (start.kind !== 'time' || rows.length === 0) return null;
  const ns = parseNanos(start.ns);
  const times: bigint[] = [];
  for (const r of rows) times.push(parseNanos(r.row.t));
  // The end of a span (a bar of the chart opens the list at its last nanosecond) reads as the whole second
  // it ends at: the place between the two instants is the same.
  const shown = (ns + 1n) % 1_000_000_000n === 0n ? ns + 1n : ns;
  const ms = Number(shown / 1_000_000n);
  const text = `${formatNanos(shown, zone, { date: false, precision: precisionOf(shown) })} is here`;
  const title = `The time asked: ${formatNanos(shown, zone, { precision: precisionOf(shown) })} ${zoneLabel(zone, ms)}`;
  return { index: markerIndex(ns, times, order), text, title };
}

export function List({ virtual }: { virtual?: VirtualOverrides } = {}) {
  const ls = useListSession();
  const { session, top, bottom } = ls;
  const { zone, rec } = useAddressParams('zone', 'rec');
  const { rows, stale } = ls;
  const compact = useDensity() === 'compact';
  const liveLine = useTopLine();
  useShortcuts(LIST_KEYS);
  // Positions among the rows shown (the session's, or a failed refresh's previous rows).
  const index = useMemo(() => new Map(rows.map((r, i) => [r.row.id, i])), [rows]);
  const indexOf = (id: string) => index.get(id) ?? null;
  const table = ls.view === 'table';
  const defaults = ls.cols.length === 0;
  const cols = table ? (defaults ? DEFAULT_COLS : ls.cols) : [];
  const hl = useMemo(() => highlightOf(session.query.text), [session.query.text]);
  const [wrap, setWrap] = useWrap();
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null);
  const outerRef = useRef<HTMLDivElement>(null);
  const width = useWidth(scroller);
  const chars = Math.max(24, Math.floor((width - FIXED_PX) / CHAR_PX));
  const budget = wrap ? chars * 3 : chars + 16;

  const [cursorId, setCursorId] = useState<string | null>(null);
  // The cursor follows the open record when it changes from elsewhere ("around", previous and next), and
  // leaves when that record is not among the rows shown.
  const [cursorRec, setCursorRec] = useState(rec);
  if (rec !== cursorRec) {
    setCursorRec(rec);
    setCursorId(rec !== null && index.has(rec) ? rec : null);
  }
  const [slot, setSlot] = useState<number | null>(null);
  const [selAnchorId, setSelAnchorId] = useState<string | null>(null);
  const [menu, setMenu] = useState<MenuTarget | null>(null);
  const cursorIndex = cursorId ? indexOf(cursorId) : null;
  const selIndex = selAnchorId ? indexOf(selAnchorId) : null;

  const scrollMargin = table ? HEADER_PX : 0;
  const anchorTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const wasAtHead = useRef(true);
  const writeAnchorLater = useRef<() => void>(() => {});

  // The page does not use React Compiler; rows are memoised by hand.
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer<HTMLDivElement, Element>({
    count: rows.length,
    getScrollElement: () => scroller,
    estimateSize: () => (compact ? COMPACT_ROW_PX : ROW_PX),
    getItemKey: (i) => rows[i]?.row.id ?? i,
    overscan: 12,
    // Keeps the row at the top of the view in place when rows are added above it or let go (by key).
    anchorTo: 'end',
    scrollMargin,
    rangeExtractor: (range) => {
      // The keyboard's row and the start of a selection stay drawn, so that neither is lost off screen.
      const out = defaultRangeExtractor(range);
      for (const i of [cursorIndex, selIndex]) if (i !== null && i < range.count && !out.includes(i)) out.push(i);
      return out.sort((a, b) => a - b);
    },
    onChange: (v, sync) => {
      if (!sync && !v.isScrolling) writeAnchorLater.current();
      // Live mode cares only when the view reaches or leaves the head.
      const atHead = (v.scrollOffset ?? 0) <= 2;
      if (atHead !== wasAtHead.current) {
        wasAtHead.current = atHead;
        listHandle.notify();
      }
    },
    ...virtual,
  });

  // The row under the reader's eyes stays on its pixel while rows are inserted or let go above it. The
  // virtualizer moves the view by the height of those rows from where the view is; at a fractional device
  // pixel ratio each write lands on a whole device pixel, so those relative moves add up their rounding
  // (seen: 0.12 px a row at a ratio of 2.03, a pixel every 20 s while live). So the place is kept as the
  // user left it, in device pixels from the row's start (not rounded), and the view is put back there after each change of
  // the rows. It follows only the user's own scrolling: a change of at most a device pixel is that rounding.
  const revealHead = useRef(false);
  const reading = useRef<{ key: string; dev: number } | null>(null);
  const startOf = useRef<(key: string) => number | null>(() => null);
  startOf.current = (key) => {
    const i = index.get(key);
    const m = i === undefined ? undefined : virtualizer.measurementsCache[i];
    return m && m.key === key ? m.start - scrollMargin : null;
  };
  useEffect(() => {
    if (!scroller) return;
    const onScroll = () => {
      const dpr = window.devicePixelRatio || 1;
      const st = Math.round(scroller.scrollTop * dpr);
      const r = reading.current;
      const at = r ? startOf.current(r.key) : null;
      if (r && at !== null && Math.abs(at * dpr - st - r.dev) <= 1) return;
      const item = virtualizer.getVirtualItemForOffset(scroller.scrollTop + scrollMargin);
      reading.current = item ? { key: String(item.key), dev: (item.start - scrollMargin) * dpr - st } : null;
    };
    scroller.addEventListener('scroll', onScroll, { passive: true });
    return () => scroller.removeEventListener('scroll', onScroll);
  }, [scroller, virtualizer, scrollMargin]);
  const shownRows = useRef(rows);
  useLayoutEffect(() => {
    // After the virtualizer's own correction (its layout effect runs first), before the paint.
    if (shownRows.current === rows) return;
    shownRows.current = rows;
    const r = reading.current;
    if (!r || !scroller || revealHead.current || wasAtHead.current) return;
    const at = startOf.current(r.key);
    if (at === null) return;
    const dpr = window.devicePixelRatio || 1;
    // The nearest device pixel to the place: the row moves by less than one, and never further.
    const target = Math.round(at * dpr - r.dev) / dpr;
    if (Math.round(scroller.scrollTop * dpr) !== Math.round(target * dpr)) scroller.scrollTop = target;
  });

  // The place in the address, once the view rests: the row at the top, or none at the start of the range.
  // Written from the latest render, so that a session that has since started is never given an old row.
  const writeAnchorNow = useRef<() => void>(() => {});
  useEffect(() => {
    writeAnchorNow.current = () => {
      const v = virtualizer;
      const item = v.getVirtualItemForOffset((v.scrollOffset ?? 0) + scrollMargin);
      if (!item || session.window.size === 0) return;
      const atStart = item.index === 0 && session.window.ends.top;
      // At the place it opened at, a list opened at a time keeps that time (not the row there): a change of
      // conditions then keeps the asked time, and its marker.
      const atAskedTime = session.start.kind === 'time' && String(item.key) === session.pivot;
      ls.writeAnchor(atStart ? null : atAskedTime ? formatAnchor(session.start) : String(item.key));
    };
    writeAnchorLater.current = () => {
      if (anchorTimer.current) clearTimeout(anchorTimer.current);
      anchorTimer.current = setTimeout(() => writeAnchorNow.current(), ANCHOR_DELAY_MS);
    };
  });
  useEffect(() => () => {
    if (anchorTimer.current) clearTimeout(anchorTimer.current);
  }, []);

  // A new session starts at the top of the view, and forgets a place not yet written.
  useLayoutEffect(() => {
    if (anchorTimer.current) clearTimeout(anchorTimer.current);
    reading.current = null;
    if (scroller) scroller.scrollTop = 0;
  }, [session, scroller]);
  useLayoutEffect(() => {
    if (!revealHead.current) return;
    revealHead.current = false;
    virtualizer.scrollToOffset(0);
  });

  // A list opened at an anchor shows that row at the top, whatever arrived above it first. A scroll command
  // aims at an index, so nothing loads (and moves the indexes) until the row is in view.
  const revealed = useRef<unknown>(null);
  // Until the user moves the view, it stays on the row it opened at: rows still arriving above it (a second
  // page of the walk above) would otherwise leave the view on whatever row now has its index.
  const revealedAt = useRef<number | null>(null);
  const userMoved = useRef(false);
  useEffect(() => {
    userMoved.current = false;
    revealedAt.current = null;
    if (!scroller) return;
    const moved = () => (userMoved.current = true);
    const events = ['wheel', 'touchmove', 'keydown', 'pointerdown'] as const;
    for (const e of events) scroller.addEventListener(e, moved, { passive: true });
    return () => {
      for (const e of events) scroller.removeEventListener(e, moved);
    };
  }, [scroller, session]);
  useLayoutEffect(() => {
    if (session.pivot === null) return;
    if (revealed.current === session) {
      const at = session.window.indexOf(session.pivot);
      if (userMoved.current || at === null || at === revealedAt.current) return;
      revealedAt.current = at;
      reading.current = null;
      virtualizer.scrollToIndex(at, { align: 'start' });
      return;
    }
    const i = session.window.indexOf(session.pivot);
    if (i === null) return;
    const r = virtualizer.range;
    // At the top of the list it is in view, but rows still to come above it would move it.
    if (i === 0 && !session.topStarted) return;
    if (i === 0 || (r && i >= r.startIndex && i <= r.endIndex)) {
      revealed.current = session;
      revealedAt.current = i;
      return;
    }
    reading.current = null;
    virtualizer.scrollToIndex(i, { align: 'start' });
  });

  // Loads where the view nears an end. Never goes on by itself after the 20-second rule, a stop or a failure.
  const items = virtualizer.getVirtualItems();
  const range = virtualizer.range;
  const first = range?.startIndex ?? null;
  const last = range?.endIndex ?? null;
  useEffect(() => {
    const n = rows.length;
    // Before the view is measured there is nothing to be near; rows added since this render move the
    // indexes, and the render they cause looks again.
    if (first === null || last === null || rows !== session.window.rows) return;
    // Until the view has moved to the row it opens at, the range is that of the top of the list.
    if (session.pivot !== null && revealed.current !== session) return;
    const nearTop = first < PREFETCH;
    const nearBottom = last >= n - PREFETCH;
    // A view that spans both ends of a full list would load and let go forever.
    if (n >= session.window.max && nearTop && nearBottom) return;
    if (nearBottom && session.demand('bottom', bottom) === 'more') bottom.more();
    if (nearTop && session.demand('top', top) === 'more') top.more();
  }, [first, last, rows, session, top, bottom, ls.version]);

  // What other features may ask of the list (live mode, "go to time").
  const { restart } = ls;
  const writeAnchor = ls.writeAnchor;
  useEffect(
    () =>
      listHandle.register({
        state: () => ({
          key: session.key,
          order: session.order,
          head: session.window.edge('top') ?? null,
          atHead: session.window.ends.top && (virtualizer.scrollOffset ?? 0) <= 2,
          topLetGo: session.window.trimmed.top,
        }),
        add: (more) => {
          // At the head the view stays there and shows the new rows; elsewhere the virtualizer keeps the row
          // at the top of the view in place (by key) when rows are inserted above it.
          const atHead = session.window.ends.top && (virtualizer.scrollOffset ?? 0) <= 2;
          const added = session.add(more);
          if (added > 0 && atHead) revealHead.current = true;
          listHandle.notify();
          return added;
        },
        replaceHead: (head) => {
          if (!session.replaceHead(head)) return false;
          // The rows the view showed are gone: the view goes to the head, the place to the start of the range.
          revealHead.current = true;
          reading.current = null;
          if (anchorTimer.current) clearTimeout(anchorTimer.current);
          writeAnchor(null);
          setCursorId((id) => (id !== null && session.window.has(id) ? id : null));
          setSlot(null);
          listHandle.notify();
          return true;
        },
        goToHead: () => {
          reading.current = null;
          if (session.window.ends.top) virtualizer.scrollToOffset(0);
          else restart({ kind: 'end' });
        },
        // The same as `openListAt`; also when the address already holds that place, the list goes there again.
        goTo: (anchor) => {
          openListAt(anchor);
          restart(parseAnchor(anchor) ?? { kind: 'end' });
        },
      }),
    [session, virtualizer, restart, writeAnchor],
  );
  useEffect(() => listHandle.notify(), [ls.version]);

  // The start of a selection, kept drawn while the user drags past it.
  useEffect(() => {
    if (!scroller) return;
    const onSel = () => {
      const sel = document.getSelection();
      const inside = sel && !sel.isCollapsed && sel.anchorNode && scroller.contains(sel.anchorNode);
      setSelAnchorId(inside ? rowIdOf(sel.anchorNode) : null);
    };
    document.addEventListener('selectionchange', onSel);
    return () => document.removeEventListener('selectionchange', onSel);
  }, [scroller]);

  const shape: CopyShape = table ? { view: 'table', cols } : { view: 'lines' };

  const openMenuAt = (el: HTMLElement) => {
    const id = rowIdOf(el);
    const i = id ? indexOf(id) : null;
    const key = el.dataset.path;
    if (i === null || !key || !outerRef.current) return;
    const value = valuesOrNone(rows[i]!, key)[Number(el.dataset.nth ?? 0)] ?? null;
    const box = el.getBoundingClientRect();
    setMenu({ key, value, x: box.left, y: box.bottom });
  };
  // The list keeps the keyboard when the menu closes: Escape gives the scroller the focus at once (the menu
  // opened at a point has no trigger), and any other close gives it back when Radix would.
  const onMenuOpenChange = useCallback((open: boolean) => {
    if (!open) setMenu(null);
  }, []);
  const onMenuCloseFocus = useCallback(
    (e: Event) => {
      e.preventDefault();
      scroller?.focus({ preventScroll: true });
    },
    [scroller],
  );
  const menuFocus = useCallback(() => scroller, [scroller]);

  // The row under the pointer, for the chart's mark of its instant.
  const onPointerOver = (e: MouseEvent<HTMLDivElement>) => {
    const id = rowIdOf(e.target as Node);
    const i = id ? indexOf(id) : null;
    rowsStore().setHovered(id, i !== null ? rows[i]!.row.t : undefined);
  };

  const moveTo = (i: number) => {
    const lr = rows[i];
    if (!lr) return;
    setCursorId(lr.row.id);
    setSlot(null);
    virtualizer.scrollToIndex(i, { align: 'auto' });
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const n = rows.length;
    if (n === 0 || e.target !== e.currentTarget) return;
    const visible = range ? Math.max(1, range.endIndex - range.startIndex) : 10;
    const from = cursorIndex ?? (range?.startIndex ?? 0);
    const step = (d: number) => (cursorIndex === null ? from : Math.min(n - 1, Math.max(0, from + d)));
    switch (e.key) {
      case 'ArrowDown':
        moveTo(step(1));
        break;
      case 'ArrowUp':
        moveTo(step(-1));
        break;
      case 'PageDown':
        moveTo(step(visible));
        break;
      case 'PageUp':
        moveTo(step(-visible));
        break;
      case 'Home':
        moveTo(0);
        break;
      case 'End':
        moveTo(n - 1);
        break;
      case 'Enter':
        if (cursorIndex === null) return;
        openRecord(rows[cursorIndex]!.row.id);
        break;
      case 'ArrowRight':
      case 'ArrowLeft': {
        if (cursorIndex === null) return;
        const count = scroller?.querySelectorAll(`[data-index="${cursorIndex}"] [data-slot]`).length ?? 0;
        if (count === 0) return;
        const d = e.key === 'ArrowRight' ? 1 : -1;
        setSlot(Math.min(count - 1, Math.max(0, (slot ?? (d > 0 ? -1 : 1)) + d)));
        break;
      }
      case 'ContextMenu':
      case 'F10': {
        if (e.key === 'F10' && !e.shiftKey) return;
        if (cursorIndex === null) return;
        const el = scroller?.querySelector<HTMLElement>(`[data-index="${cursorIndex}"] [data-slot="${slot ?? 0}"]`);
        if (el) openMenuAt(el);
        break;
      }
      default:
        return;
    }
    e.preventDefault();
  };

  const onClick = (e: MouseEvent<HTMLDivElement>) => {
    const id = rowIdOf(e.target as Node);
    if (!id) return;
    // A drag that selected text is not a click on the row.
    const sel = document.getSelection();
    if (sel && !sel.isCollapsed && scroller?.contains(sel.anchorNode)) return;
    setCursorId(id);
    setSlot(null);
    openRecord(id);
  };

  const onContextMenu = (e: MouseEvent<HTMLDivElement>) => {
    const el = (e.target as Element).closest<HTMLElement>('[data-path]');
    if (!el) return;
    e.preventDefault();
    openMenuAt(el);
  };

  const onCopy = (e: ClipboardEvent<HTMLDivElement>) => {
    const sel = document.getSelection();
    let from: number | null;
    let to: number | null;
    if (!sel || sel.isCollapsed) {
      // Nothing selected: the keyboard's row.
      from = to = cursorIndex;
    } else {
      const a = rowIdOf(sel.anchorNode);
      const f = rowIdOf(sel.focusNode);
      // Within one row the browser copies what was selected.
      if (!a || !f || a === f) return;
      from = indexOf(a);
      to = indexOf(f);
    }
    if (from === null || to === null) return;
    const [lo, hi] = from <= to ? [from, to] : [to, from];
    const text: string[] = [];
    for (let i = lo; i <= hi; i++) text.push(rowText(rows[i]!, zone, shape));
    e.clipboardData.setData('text/plain', text.join('\n'));
    e.preventDefault();
  };

  // A gone start anchor is said by the note above the list, not again among the issues.
  const issues = scopedIssueLines(
    mergeIssues(top.issues, bottom.issues).filter((i) => !(session.anchorGone && i.kind === 'anchor_gone')),
    'listed',
  );
  const edge = (side: Side, view: PartsView<RowsAcc>) =>
    lineOf(edgeWords({
      requested: session.request(side) !== null && session.current(side, view),
      state: view.state,
      hasMore: view.hasMore,
      direction: session.direction(side),
      covered: view.covered,
      window: { after: session.query.after, before: session.query.before },
      found: session.found(side, view),
      estimateMs: view.estimateMs,
      ends: session.window.ends[side] && rows.length > 0,
      trimmed: session.window.trimmed[side],
      zone,
      empty: rows.length === 0,
      edgeT: (side === 'top' ? rows[0] : rows[rows.length - 1])?.row.t ?? null,
    }), view);
  const window_ = { after: session.query.after, before: session.query.before };
  const topFeeder = edge('top', top);
  // The top line: a failed refresh first, then the top's own loading or failure, then what live mode says.
  const topLine: TopLine | null = stale
    ? { text: `As of ${instant(stale.asOf, window_, zone)}: could not refresh. ${stale.message}`, failed: true, action: { label: 'Retry', run: bottom.retry } }
    : topFeeder && (topFeeder.action || topFeeder.failed)
      ? topFeeder
      : (liveLine ?? topFeeder);
  const bottomLine = stale ? null : edge('bottom', bottom);
  // The lines are not live regions; the list's own failures are said once, politely (live says its own).
  const ownFailure = stale ? topLine?.text : topFeeder?.failed ? topFeeder.text : bottomLine?.failed ? bottomLine.text : null;
  useEffect(() => {
    if (ownFailure) announce(ownFailure);
  }, [ownFailure]);
  const empty = !stale && rows.length === 0 && session.window.ends.bottom && isAtRest(bottom.state) && session.window.ends.top;
  // A body search that ended or paused with nothing found: an id is more often in an attribute.
  const text = session.query.text;
  const pausedEmpty = !stale && rows.length === 0 && bottom.state.kind === 'counting' && bottom.state.waiting !== null;
  const offerAll = !!text && text.value !== '' && text.scope === 'body' && (empty || pausedEmpty);
  const outside = !session.anchorGone && typeof ls.note === 'object' && ls.note !== null ? ls.note : null;
  const anchorNote = session.anchorGone
    ? 'The record of this link no longer exists; the list opens where it was.'
    : outside
      ? outsideWords(outside, session.order, zone)
      : (ls.note as string | null);
  const marker = timeMarker(session.start, rows, session.order, zone);
  const firstMs = rows[0] ? Number(parseNanos(rows[0].row.t) / 1_000_000n) : session.query.before * 1000;

  return (
    <div ref={outerRef} className="relative flex h-full min-h-0 flex-col" data-testid="list" data-density={compact ? 'compact' : 'comfortable'}>
      {/* One row that never wraps: a count that grows ("(at most 5,000 are held)") must not push the rows down. */}
      <div className="flex items-center gap-2 overflow-hidden whitespace-nowrap border-b border-line px-3 py-1 text-xs" data-testid="list-toolbar">
        <div className="flex shrink-0 overflow-hidden rounded border border-line" role="group" aria-label="Show as">
          {(['lines', 'table'] as const).map((v) => (
            <button key={v} type="button" aria-pressed={ls.view === v} className={`px-2 py-0.5 ${ls.view === v ? 'bg-accent text-accent-fg' : ''}`} onClick={() => ls.setOwn({ view: v })}>
              {v === 'lines' ? 'Lines' : 'Table'}
            </button>
          ))}
        </div>
        <div className="flex shrink-0 overflow-hidden rounded border border-line" role="group" aria-label="Order">
          {(['newest', 'oldest'] as const).map((o) => (
            <button
              key={o}
              type="button"
              aria-pressed={ls.order === o}
              className={`px-2 py-0.5 ${ls.order === o ? 'bg-accent text-accent-fg' : ''}`}
              onClick={() => {
                if (o === ls.order) return;
                // Keeps the place: the row at the top of the view stays at the top in the other order.
                const item = virtualizer.getVirtualItemForOffset((virtualizer.scrollOffset ?? 0) + scrollMargin);
                const topRow = item && !(item.index === 0 && session.window.ends.top) ? rows[item.index] : undefined;
                ls.restart(topRow ? { kind: 'id', id: topRow.row.id } : { kind: 'end' });
                ls.setOwn({ order: o });
              }}
            >
              {o === 'newest' ? 'Newest first' : 'Oldest first'}
            </button>
          ))}
        </div>
        <button type="button" aria-pressed={wrap} className={`shrink-0 rounded border border-line px-2 py-0.5 ${wrap ? 'bg-accent text-accent-fg' : ''}`} onClick={() => setWrap(!wrap)}>
          Wrap
        </button>
        <span className="min-w-0 truncate text-muted" data-testid="list-count">
          {`${plural(rows.length, 'row')} loaded`}
          {session.window.trimmed.top || session.window.trimmed.bottom ? ` (at most ${session.window.max.toLocaleString('en-US')} are held)` : ''}
        </span>
        <span className="min-w-0 truncate text-muted">times in {zoneLabel(zone, firstMs)}</span>
        {table && defaults ? <span className="min-w-0 truncate text-muted">Add columns with “Show as column” in a value’s menu.</span> : null}
      </div>
      {anchorNote ? (
        <div role="status" className="flex flex-wrap items-center gap-2 border-b border-amber-400 bg-amber-50 px-3 py-1 text-xs text-amber-900 dark:bg-amber-950 dark:text-amber-100" data-testid="list-note">
          {anchorNote}
          {outside?.at ? <WidenToInclude ns={outside.at.ns} /> : null}
        </div>
      ) : null}
      <EdgeLine side="top" state={stale ? 'stale' : top.state.kind} line={topLine} />
      <div
        ref={setScroller}
        tabIndex={0}
        role="listbox"
        aria-label="Log records"
        aria-activedescendant={cursorIndex !== null ? `list-row-${cursorIndex}` : undefined}
        className="relative min-h-0 flex-1 overflow-auto outline-none focus-visible:ring-2 focus-visible:ring-accent"
        onKeyDown={onKeyDown}
        onClick={onClick}
        onContextMenu={onContextMenu}
        onCopy={onCopy}
        onMouseOver={onPointerOver}
        onMouseLeave={() => rowsStore().setHovered(null)}
        data-testid="list-scroller"
      >
        {table ? <TableHeader cols={cols} defaults={defaults} onRemove={(c) => ls.setOwn({ cols: ls.cols.filter((x) => x !== c) })} /> : null}
        {empty ? <p className="px-3 pt-4 text-muted">No records match in this range.</p> : null}
        {offerAll ? (
          <p className="flex flex-wrap items-center gap-2 px-3 pt-2 text-muted" data-testid="list-search-all">
            {empty ? 'The text was searched in the body only.' : 'Nothing found in the body so far.'}
            <button type="button" className="rounded border border-line px-1.5 leading-5 text-fg" onClick={searchAllFields}>
              Search all fields
            </button>
          </p>
        ) : null}
        <div style={{ height: virtualizer.getTotalSize() - scrollMargin, position: 'relative', minWidth: table ? 'max-content' : undefined }}>
          {items.map((it) => {
            const lr = rows[it.index]!;
            const prev = rows[it.index - 1];
            const next = rows[it.index + 1];
            const t = parseNanos(lr.row.t);
            const look = {
              lr,
              zone,
              precision: precisionAmong(prev && parseNanos(prev.row.t), t, next && parseNanos(next.row.t)),
              wrap,
              budget,
              hl,
              cursor: it.index === cursorIndex,
              slot: it.index === cursorIndex ? slot : null,
              open: lr.row.id === rec,
              fresh: session.fresh.has(lr.row.id),
              compact,
            };
            return (
              <div
                key={it.key}
                id={`list-row-${it.index}`}
                role="option"
                aria-selected={it.index === cursorIndex}
                data-index={it.index}
                data-row-id={lr.row.id}
                ref={virtualizer.measureElement}
                className="absolute left-0 top-0 w-full"
                style={{ transform: `translateY(${it.start - scrollMargin}px)` }}
              >
                {session.gaps.has(lr.row.id) ? (
                  <div className="flex items-center gap-2 px-2 py-0.5 text-[11px] text-muted" data-testid="skipped-lines">
                    <span aria-hidden className="h-px flex-1 bg-line" />
                    <span>lines skipped here (a condition follows every line)</span>
                    <span aria-hidden className="h-px flex-1 bg-line" />
                  </div>
                ) : null}
                {marker && marker.index === it.index ? <TimeMarker text={marker.text} title={marker.title} /> : null}
                {table ? <TableRow {...look} cols={cols} /> : <LineRow {...look} />}
                {marker && marker.index === rows.length && it.index === rows.length - 1 ? <TimeMarker text={marker.text} title={marker.title} /> : null}
              </div>
            );
          })}
        </div>
      </div>
      <EdgeLine side="bottom" state={bottom.state.kind} line={bottomLine} />
      {/* Below the list: issues arrive with parts while the user scrolls, and a line above would move the rows. */}
      {issues.length > 0 ? (
        <div role="status" className="border-t border-line px-3 py-1 text-xs text-amber-800 dark:text-amber-200" data-testid="list-issues">
          {issues.map((l) => (
            <p key={l}>{l}</p>
          ))}
        </div>
      ) : null}
      {menu ? <ValueMenu key={`${menu.x},${menu.y}`} fieldKey={menu.key} value={menu.value} open onOpenChange={onMenuOpenChange} onCloseAutoFocus={onMenuCloseFocus} returnFocusTo={menuFocus} at={{ x: menu.x, y: menu.y }} /> : null}
    </div>
  );
}

export type { Virtualizer };
