// The record tab: the record's own facts, the body (text, a JSON body as a tree, or a map body's tree), and
// Attributes, Scope and Resource as groups that fold. The search box filters all of them by name and value,
// marks every match, counts them and steps through them, unfolding what holds the current one. Wide records
// and bodies of megabytes stay usable: a group draws its first entries until asked for all, long values
// fold, and a value of megabytes is shown in a box that lays out only the lines in view.

import { createContext, useContext, useDeferredValue, useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { nanosToMillis, parseNanos, type Row } from '../../api/wire';
import { FieldMark } from '../../components/FieldMark';
import { LevelMark } from '../../components/LevelMark';
import { TimeText } from '../../components/TimeText';
import { ValueMenu } from '../../components/ValueMenu';
import { Tooltip } from '../../components/ui/Tooltip';
import { shortName } from '../../lib/fieldpath';
import { lookOf } from '../../lib/level';
import { SERVICE_KEY } from '../../lib/row';
import { scrollIntoRegion } from '../../lib/scroll';
import { formatNanos, zoneLabel, type Zone } from '../../lib/time';
import { notify } from '../../state/announce';
import type { LoadedRow } from '../../state/rows';
import { BigText } from './BigText';
import { ancestorsOf, filterJson, initiallyOpen, innerWords, JSON_FIRST, parseJsonBody, type JNode } from './json';
import {
  bodyTree,
  bytesText,
  countLeaves,
  cutMap,
  filterEntries,
  filterTree,
  flagsText,
  groupsOf,
  levelSourceWords,
  matchesText,
  timeSourceWords,
  type BodyNode,
  type Entry,
  type GroupId,
} from './model';
import { findMatches, matchWords, segmentsOf, type Found, type Match, type Target } from './search';

/** Entries a group draws before "show all": enough to read, few enough for records with hundreds. */
export const GROUP_FIRST = 100;
/** A value longer than this, or with more lines, is folded. */
export const FOLD_CHARS = 600;
export const FOLD_LINES = 8;
/** A value longer than this is shown whole in a box that lays out only the lines in view. */
export const BIG_CHARS = 20_000;
/**
 * A value longer than this also gets "copy the whole value" beside it: the menu's label shows only the value's
 * start (the shared menu clips it), so the menu is not where one sees what is copied.
 */
export const MENU_CHARS = 1_000;

export interface WholeState {
  /** Every value is whole (nothing was cut, or the record was asked with `record`). */
  whole: boolean;
  /** The values cut cannot be had whole: `record` itself answered them cut (R11). */
  final: boolean;
  fetching: boolean;
  error: string | null;
  load(): void;
}

// ---------------------------------------------------------------------------
// The search's state, read by every place that draws text

interface Hl {
  len: number;
  found: Found;
  current: Match | null;
  /** The path of the field or JSON node that holds the current match, to unfold its parents. */
  currentPath: string | null;
}

const NO_HL: Hl = { len: 0, found: { matches: [], capped: false, byKey: new Map() }, current: null, currentPath: null };
const HlContext = createContext<Hl>(NO_HL);

function pathOfKey(key: string): string | null {
  if (key.startsWith('n:')) return key.slice(2);
  if (key.startsWith('v:')) return key.slice(2, key.lastIndexOf(':'));
  if (key.startsWith('jn:') || key.startsWith('jv:')) return key.slice(3);
  return null;
}

/** Text with its matches marked; `[start, end)` of it. */
function Marked({ k, text, start = 0, end = text.length }: { k: string; text: string; start?: number; end?: number }) {
  const hl = useContext(HlContext);
  const offsets = hl.found.byKey.get(k);
  if (!offsets) return <>{start === 0 && end === text.length ? text : text.slice(start, end)}</>;
  const current = hl.current?.key === k ? hl.current.offset : null;
  return (
    <>
      {segmentsOf(text, start, end, offsets, hl.len, current).map((s, i) =>
        s.mark === 'none' ? (
          <span key={i}>{s.text}</span>
        ) : (
          <mark key={i} data-current={s.mark === 'current' || undefined} className={s.mark === 'current' ? 'rounded-sm bg-orange-400 text-black' : 'rounded-sm bg-amber-200 text-inherit dark:bg-amber-700/60'}>
            {s.text}
          </mark>
        ),
      )}
    </>
  );
}

/** A whole-target match (a full path, a fact) draws a ring instead of a mark. */
function useWhole(k: string): 'none' | 'match' | 'current' {
  const hl = useContext(HlContext);
  const offsets = hl.found.byKey.get(k);
  if (!offsets?.includes(-1)) return 'none';
  return hl.current?.key === k && hl.current.offset === -1 ? 'current' : 'match';
}

const ringClass = (w: 'none' | 'match' | 'current') => (w === 'current' ? 'rounded-sm ring-2 ring-orange-400' : w === 'match' ? 'rounded-sm ring-1 ring-amber-400' : '');

// ---------------------------------------------------------------------------

type BodyMode = 'tree' | 'text';

export function RecordFields({ rec, zone, whole, folded, onFold }: { rec: LoadedRow; zone: Zone; whole: WholeState; folded: ReadonlySet<GroupId>; onFold(g: GroupId): void }) {
  const [term, setTerm] = useState('');
  const deferred = useDeferredValue(term);
  const { row, resource, scope } = rec;
  const groups = useMemo(() => groupsOf(row, resource, scope), [row, resource, scope]);
  const tree = useMemo(() => bodyTree(row.fields, cutMap(row)), [row]);
  const bodyCut = useMemo(() => cutMap(row).get('body') ?? [], [row]);
  // A cut body is not whole JSON; it is parsed once it is whole.
  const json = useMemo(() => (row.body !== undefined && bodyCut.length === 0 ? parseJsonBody(row.body) : null), [row.body, bodyCut]);
  const [mode, setMode] = useState<BodyMode>('tree');
  const bodyMode: BodyMode = json ? mode : 'text';
  const facts = useMemo(() => factsOf(row, resource, zone), [row, resource, zone]);

  const targets = useMemo(() => targetsOf(facts, row, tree, bodyMode === 'tree' ? json : null, groups), [facts, row, tree, bodyMode, json, groups]);
  const found = useMemo(() => findMatches(targets, deferred), [targets, deferred]);
  const [at, setAt] = useState({ term: '', index: 0 });
  const index = at.term === deferred ? Math.min(at.index, Math.max(0, found.matches.length - 1)) : 0;
  const current = found.matches[index] ?? null;
  const hl = useMemo<Hl>(
    () => ({ len: deferred.trim().length, found, current, currentPath: current ? pathOfKey(current.key) : null }),
    [deferred, found, current],
  );
  const where = useMemo(() => {
    const m = new Map<string, Target>();
    for (const t of targets) m.set(t.key, t);
    return m;
  }, [targets]);
  const currentTarget = current ? (where.get(current.key) ?? null) : null;
  const inGroup = useMemo(() => {
    const m = new Map<string, number>();
    for (const x of found.matches) {
      const g = where.get(x.key)?.group ?? '';
      m.set(g, (m.get(g) ?? 0) + 1);
    }
    return m;
  }, [found, where]);

  const step = (d: 1 | -1) => {
    const n = found.matches.length;
    if (n === 0) return;
    setAt({ term: deferred, index: (index + d + n) % n });
  };

  const root = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!current) return;
    const el = root.current?.querySelector('[data-current]');
    // A match inside the box of a large value is brought into view by that box.
    if (el && !el.closest('[data-testid="big-text"]')) scrollIntoRegion(el, 'center');
  }, [current]);

  const filtering = deferred.trim() !== '';
  const shownFacts = facts.filter((f) => matchesText(deferred, f.name, ...f.texts));
  const bodyText = row.body !== undefined && (bodyMode === 'text' || !json) && matchesText(deferred, 'body', row.body) ? row.body : null;
  const shownTree = useMemo(() => filterTree(tree, deferred), [tree, deferred]);
  const shownJson = useMemo(() => (json && bodyMode === 'tree' ? filterJson(json.children, deferred) : []), [json, bodyMode, deferred]);
  const shownGroups = groups.filter((g) => g.id !== 'body').map((g) => ({ ...g, entries: filterEntries(g.entries, deferred), total: g.entries.length }));
  const jsonMatches = json && bodyMode === 'tree' && (shownJson.length > 0 || matchesText(deferred, 'body'));
  const bodyShown = !filtering || bodyText !== null || shownTree.length > 0 || jsonMatches;
  const anything = shownFacts.length > 0 || bodyShown || shownGroups.some((g) => g.entries.length > 0);
  const isOpen = (g: GroupId) => !folded.has(g) || currentTarget?.group === g;

  const onSearchKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      step(e.shiftKey ? -1 : 1);
    } else if (e.key === 'Escape' && term !== '') {
      e.preventDefault();
      setTerm('');
    }
  };

  return (
    <HlContext.Provider value={hl}>
      <div ref={root} className="flex flex-col gap-2" data-testid="record-fields">
        {/* The search stays in view while the panel scrolls to a match. */}
        <div className="sticky top-0 z-10 flex items-center gap-1 bg-panel py-0.5">
          <input
            type="search"
            value={term}
            onChange={(e) => setTerm(e.target.value)}
            onKeyDown={onSearchKey}
            placeholder="Search this record: names and values"
            aria-label="Search this record by name or value; Enter for the next match, Shift+Enter for the previous"
            aria-describedby="record-search-count"
            className="min-w-0 flex-1 rounded border border-line bg-bg px-2 py-1"
            data-testid="record-filter"
          />
          {filtering ? (
            <>
              <span id="record-search-count" className="shrink-0 text-xs text-muted tabular-nums" data-testid="record-search-count">
                {matchWords(found, index)}
              </span>
              <button type="button" className="shrink-0 rounded border border-line px-1.5 disabled:opacity-40" aria-label="Previous match (Shift+Enter)" title="Previous match (Shift+Enter)" disabled={found.matches.length === 0} onClick={() => step(-1)}>
                ↑
              </button>
              <button type="button" className="shrink-0 rounded border border-line px-1.5 disabled:opacity-40" aria-label="Next match (Enter)" title="Next match (Enter)" disabled={found.matches.length === 0} onClick={() => step(1)}>
                ↓
              </button>
            </>
          ) : null}
        </div>
        {filtering && !anything ? <div className="text-muted">Nothing in this record matches “{deferred.trim()}”.</div> : null}

        {/* The panel at its least is narrower than a time with its zone: a time wraps before its zone, and any other
            value wraps anywhere. */}
        {shownFacts.length > 0 ? (
          <dl className="grid grid-cols-[6.5rem_minmax(0,1fr)] gap-x-2 gap-y-0.5 [&_dd]:[overflow-wrap:anywhere] [&_time]:inline-flex [&_time]:flex-wrap [&_time]:items-baseline" data-testid="record-facts">
            {shownFacts.map((f) => (
              <FactRow key={f.name} name={f.name}>
                {f.render()}
              </FactRow>
            ))}
          </dl>
        ) : null}

        {bodyShown ? (
          <GroupBox
            id="body"
            title="Body"
            count={bodyText !== null || (json && bodyMode === 'tree') ? null : countLeaves(shownTree)}
            total={null}
            open={isOpen('body')}
            matchesInside={inGroup.get('body') ?? 0}
            onFold={onFold}
            extra={
              json ? (
                <span className="ml-auto flex gap-0.5 text-xs font-normal" role="group" aria-label="Show the body as">
                  {(['tree', 'text'] as const).map((m) => (
                    <button key={m} type="button" aria-pressed={bodyMode === m} onClick={() => setMode(m)} className={`rounded border border-line px-1 ${bodyMode === m ? 'bg-accent text-accent-fg' : ''}`}>
                      {m === 'tree' ? 'Tree' : 'Text'}
                    </button>
                  ))}
                </span>
              ) : null
            }
          >
            {row.body !== undefined && json && bodyMode === 'tree' ? (
              <JsonTree root={json} nodes={shownJson} filtering={filtering} whole={whole} />
            ) : bodyText !== null ? (
              bodyText === '' ? (
                <div className="text-muted">The body is an empty text.</div>
              ) : (
                <ValueLine mkey="v:body:0" fieldKey="body" value={bodyText} cut={bodyCut[0] ?? null} whole={whole} label="the body" />
              )
            ) : row.body === undefined && tree.length === 0 ? (
              <div className="text-muted">The record has no body.</div>
            ) : (
              <BodyTree nodes={shownTree} whole={whole} open={filtering} />
            )}
          </GroupBox>
        ) : null}

        {shownGroups.map((g) =>
          filtering && g.entries.length === 0 ? null : (
            <GroupBox
              key={g.id}
              id={g.id}
              title={g.title}
              count={g.entries.length}
              total={filtering ? g.total : null}
              open={isOpen(g.id)}
              matchesInside={inGroup.get(g.id) ?? 0}
              onFold={onFold}
            >
              {g.total === 0 ? <div className="text-muted">None.</div> : <Entries entries={g.entries} whole={whole} showAt={currentTarget?.group === g.id ? currentTarget.entry : -1} />}
            </GroupBox>
          ),
        )}
      </div>
    </HlContext.Provider>
  );
}

// ---------------------------------------------------------------------------
// Where the search looks, in the order the panel draws

function targetsOf(facts: Fact[], row: Row, tree: BodyNode[], json: JNode | null, groups: ReturnType<typeof groupsOf>): Target[] {
  const out: Target[] = [];
  for (const f of facts) out.push({ key: `f:${f.name}`, text: [f.name, ...f.texts].join(' '), group: 'facts', entry: 0 });
  if (json) {
    const walk = (nodes: readonly JNode[], top: number) => {
      for (let i = 0; i < nodes.length; i++) {
        const n = nodes[i]!;
        out.push({ key: `jn:${n.path}`, text: n.key, group: 'body', entry: top < 0 ? i : top });
        if (n.children.length === 0) out.push({ key: `jv:${n.path}`, text: n.value, group: 'body', entry: top < 0 ? i : top });
        else walk(n.children, top < 0 ? i : top);
      }
    };
    walk(json.children, -1);
  } else if (row.body !== undefined) out.push({ key: 'v:body:0', text: row.body, group: 'body', entry: 0 });
  else {
    const walk = (nodes: readonly BodyNode[]) => {
      for (const n of nodes) {
        out.push({ key: `n:${n.path}`, text: n.name, alt: n.path, group: 'body', entry: 0 });
        for (let i = 0; i < n.values.length; i++) out.push({ key: `v:${n.path}:${i}`, text: n.values[i]!, group: 'body', entry: 0 });
        walk(n.children);
      }
    };
    walk(tree);
  }
  for (const g of groups) {
    if (g.id === 'body') continue;
    for (let e = 0; e < g.entries.length; e++) {
      const entry = g.entries[e]!;
      out.push({ key: `n:${entry.path}`, text: shortName(entry.path), alt: entry.path, group: g.id, entry: e });
      for (let i = 0; i < entry.values.length; i++) out.push({ key: `v:${entry.path}:${i}`, text: entry.values[i]!, group: g.id, entry: e });
    }
  }
  return out;
}

// ---------------------------------------------------------------------------
// The record's own facts

interface Fact {
  name: string;
  /** What the search box matches besides the name. */
  texts: string[];
  render(): ReactNode;
}

/** A time as copied: what is shown, nine digits and the zone. */
function timeText(ns: bigint, zone: Zone): string {
  return `${formatNanos(ns, zone, { precision: 'ns' })} ${zoneLabel(zone, nanosToMillis(ns))}`;
}

function factsOf(row: Row, resource: LoadedRow['resource'], zone: Zone): Fact[] {
  const out: Fact[] = [];
  const t = parseNanos(row.t);
  const sourceWords = timeSourceWords(row.t_source);
  out.push({
    name: 'time',
    texts: [timeText(t, zone), sourceWords],
    render: () => (
      <span data-testid="record-time">
        <ValueMenu fieldKey="time" value={timeText(t, zone)} actions="copy">
          <button type="button" className="text-left hover:underline">
            <TimeText ns={t} zone={zone} precision="ns" />
          </button>
        </ValueMenu>
        <span className="ml-1 text-xs text-muted" data-testid="record-time-source">
          ({sourceWords})
        </span>
      </span>
    ),
  });
  if (row.observed !== undefined && row.t_source !== 'observed') {
    const o = parseNanos(row.observed);
    out.push({
      name: 'observed',
      texts: [timeText(o, zone)],
      render: () => (
        <ValueMenu fieldKey="observed" value={timeText(o, zone)} actions="copy">
          <button type="button" className="text-left hover:underline">
            <TimeText ns={o} zone={zone} precision="ns" />
          </button>
        </ValueMenu>
      ),
    });
  }
  const look = lookOf(row.level);
  const levelFrom = levelSourceWords(row);
  out.push({
    name: 'level',
    texts: [look.name, row.level ?? '', levelFrom, row.severity_text ?? '', String(row.severity_number ?? '')],
    render: () => (
      <span className="flex flex-wrap items-center gap-x-1" data-testid="record-level">
        <ValueMenu fieldKey="level" value={row.level}>
          <button type="button" className="rounded px-0.5 hover:bg-accent/20">
            <LevelMark level={row.level} withName />
          </button>
        </ValueMenu>
        <span className="text-xs text-muted" data-testid="record-level-source">
          ({levelFrom})
        </span>
        {row.severity_text !== undefined || row.severity_number !== undefined ? (
          <span className="text-muted">
            sent as{' '}
            {row.severity_text !== undefined ? (
              <ValueMenu fieldKey="severity_text" value={row.severity_text}>
                <button type="button" className="font-mono text-fg hover:underline">
                  {row.severity_text}
                </button>
              </ValueMenu>
            ) : null}
            {row.severity_text !== undefined && row.severity_number !== undefined ? ', number ' : row.severity_number !== undefined ? 'number ' : ''}
            {row.severity_number !== undefined ? (
              <ValueMenu fieldKey="severity_number" value={String(row.severity_number)}>
                <button type="button" className="font-mono text-fg hover:underline">
                  {row.severity_number}
                </button>
              </ValueMenu>
            ) : null}
          </span>
        ) : null}
      </span>
    ),
  });
  let service: string | null = null;
  for (const [k, v] of resource) if (k === 'service.name') service = v;
  out.push({
    name: 'service',
    texts: [service ?? 'no service name'],
    render: () => (
      <ValueMenu fieldKey={SERVICE_KEY} value={service}>
        <button type="button" className={`break-all text-left font-mono hover:underline ${service === null ? 'text-muted' : ''}`} data-testid="record-service">
          {service ?? 'no service name'}
        </button>
      </ValueMenu>
    ),
  });
  const plain = (name: string, key: string, v: string | undefined) => {
    if (v === undefined) return;
    out.push({
      name,
      texts: [v],
      render: () => (
        <ValueMenu fieldKey={key} value={v}>
          <button type="button" className="break-all text-left font-mono hover:underline">
            {v}
          </button>
        </ValueMenu>
      ),
    });
  };
  plain('event', 'event_name', row.event_name);
  plain('trace id', 'trace_id', row.trace_id);
  plain('span id', 'span_id', row.span_id);
  if (row.flags !== undefined) {
    const text = flagsText(row.flags);
    out.push({
      name: 'flags',
      texts: [text],
      render: () => (
        <ValueMenu fieldKey="flags" value={text} actions="copy">
          <button type="button" className="font-mono hover:underline">
            {text}
          </button>
        </ValueMenu>
      ),
    });
  }
  return out;
}

function FactRow({ name, children }: { name: string; children: ReactNode }) {
  const w = useWhole(`f:${name}`);
  const hl = useContext(HlContext);
  const any = hl.found.byKey.has(`f:${name}`);
  const isCurrent = hl.current?.key === `f:${name}`;
  return (
    <>
      <dt className="text-muted">{name}</dt>
      <dd className={`min-w-0 ${isCurrent ? 'rounded-sm ring-2 ring-orange-400' : any ? 'rounded-sm ring-1 ring-amber-400' : ringClass(w)}`} data-current={isCurrent || undefined}>
        {children}
      </dd>
    </>
  );
}

// ---------------------------------------------------------------------------
// Groups and their entries

function GroupBox({
  id,
  title,
  count,
  total,
  open,
  matchesInside,
  onFold,
  extra,
  children,
}: {
  id: GroupId;
  title: string;
  count: number | null;
  /** While filtering: the group's size before the filter. */
  total: number | null;
  open: boolean;
  matchesInside: number;
  onFold(g: GroupId): void;
  extra?: ReactNode;
  children: ReactNode;
}) {
  const label = count === null ? '' : total !== null ? ` (${count} of ${total})` : ` (${count})`;
  return (
    <section data-testid={`group-${id}`} data-folded={!open}>
      <h3 className="flex items-center gap-1 border-b border-line">
        <button type="button" aria-expanded={open} onClick={() => onFold(id)} className="flex min-w-0 items-center gap-1 py-0.5 text-left font-semibold">
          <span aria-hidden className="inline-block w-3 text-muted">
            {open ? '▾' : '▸'}
          </span>
          {title}
          <span className="font-normal text-muted">{label}</span>
          {!open && matchesInside > 0 ? (
            <span className="font-normal text-amber-800 dark:text-amber-200" data-testid="folded-matches">
              · {matchesInside} {matchesInside === 1 ? 'match' : 'matches'} inside
            </span>
          ) : null}
        </button>
        {extra}
      </h3>
      {open ? <div className="pt-1">{children}</div> : null}
    </section>
  );
}

function Entries({ entries, whole, showAt }: { entries: readonly Entry[]; whole: WholeState; showAt: number }) {
  const [all, setAll] = useState(false);
  const shown = all || showAt >= GROUP_FIRST ? entries : entries.slice(0, GROUP_FIRST);
  return (
    <>
      <dl className="grid grid-cols-[minmax(6rem,40%)_minmax(0,1fr)] gap-x-2 gap-y-0.5">
        {shown.map((e) => (
          <EntryRow key={e.path} entry={e} whole={whole} />
        ))}
      </dl>
      {shown.length < entries.length ? (
        <button type="button" className="mt-1 rounded border border-line px-2 py-0.5" onClick={() => setAll(true)}>
          Show all {entries.length}
        </button>
      ) : null}
    </>
  );
}

function FieldName({ path }: { path: string }) {
  const w = useWhole(`n:${path}`);
  return (
    <Tooltip content={path}>
      <span className={`inline-flex min-w-0 items-center gap-1 ${ringClass(w)}`} data-path={path} data-current={w === 'current' || undefined}>
        <FieldMark path={path} />
        <span className="truncate font-mono">
          <Marked k={`n:${path}`} text={shortName(path)} />
        </span>
      </span>
    </Tooltip>
  );
}

function EntryRow({ entry, whole }: { entry: Entry; whole: WholeState }) {
  return (
    <>
      <dt className="min-w-0 truncate text-muted" data-testid="entry-name">
        <FieldName path={entry.path} />
      </dt>
      <dd className="min-w-0" data-testid="entry-values" data-path={entry.path}>
        {entry.values.map((v, i) => (
          <ValueLine key={i} mkey={`v:${entry.path}:${i}`} fieldKey={entry.path} value={v} cut={entry.cut[i] ?? null} whole={whole} label={shortName(entry.path)} />
        ))}
      </dd>
    </>
  );
}

/** Lines in a text, counted without splitting it. */
function lineCount(s: string): number {
  let n = 1;
  for (let i = s.indexOf('\n'); i >= 0; i = s.indexOf('\n', i + 1)) n++;
  return n;
}

/** Where a folded value ends: its first lines, at most `FOLD_CHARS` characters. */
function foldEnd(value: string): number {
  let at = -1;
  for (let n = 0; n < FOLD_LINES; n++) {
    at = value.indexOf('\n', at + 1);
    if (at < 0) return Math.min(value.length, FOLD_CHARS);
  }
  return Math.min(at, FOLD_CHARS);
}

async function copyText(text: string, what: string) {
  try {
    await navigator.clipboard.writeText(text);
    notify(`Copied ${what} (${bytesText(new TextEncoder().encode(text).length)}).`);
  } catch {
    notify('The browser did not allow copying.');
  }
}

/**
 * A value with the shared menu (long ones too: its label is clipped, its actions use the value whole); long
 * values fold; a value of megabytes opens in a box of its own; a value the plugin cut says so, has no menu (a
 * cut value is not the value) and loads whole on demand.
 */
export function ValueLine({
  mkey,
  fieldKey,
  value,
  cut,
  whole,
  label,
  menu = 'all',
}: {
  mkey: string;
  fieldKey: string;
  value: string;
  cut: number | null;
  whole: WholeState;
  label: string;
  menu?: 'all' | 'copy';
}) {
  const hl = useContext(HlContext);
  const [open, setOpen] = useState(false);
  const size = useMemo(() => {
    const long = value.length > FOLD_CHARS || lineCount(value) > FOLD_LINES;
    return long ? { long, lines: lineCount(value), bytes: new TextEncoder().encode(value).length, end: foldEnd(value) } : { long, lines: 1, bytes: 0, end: value.length };
  }, [value]);
  const current = hl.current?.key === mkey ? hl.current.offset : null;
  // The current match beyond the folded part unfolds the value.
  const isOpen = open || (current !== null && current + hl.len > size.end);
  const big = value.length > BIG_CHARS;
  const wasCut = cut !== null && !whole.whole;
  const shownEnd = !size.long || isOpen ? value.length : size.end;
  const text = (
    <span className="block w-full whitespace-pre-wrap break-all text-left font-mono">
      <Marked k={mkey} text={value} end={shownEnd} />
      {shownEnd < value.length ? <span className="text-muted">…</span> : null}
    </span>
  );
  return (
    <div className="min-w-0" data-testid="value" data-folded={size.long && !isOpen} data-cut={wasCut}>
      {big && isOpen ? (
        <BigText text={value} marks={hl.found.byKey.get(mkey)} termLen={hl.len} current={current} label={`${label}, whole`} />
      ) : wasCut ? (
        <div className="hover:bg-accent/10">{text}</div>
      ) : (
        <ValueMenu fieldKey={fieldKey} value={value} actions={menu}>
          <button type="button" className="block w-full hover:bg-accent/10">
            {text}
          </button>
        </ValueMenu>
      )}
      {size.long || (!wasCut && value.length > MENU_CHARS) ? (
        <span className="flex flex-wrap gap-x-2 text-xs">
          {size.long ? (
            <button type="button" className="text-accent underline" onClick={() => setOpen(!isOpen)} aria-expanded={isOpen}>
              {isOpen ? 'fold' : `show all (${size.lines.toLocaleString('en-US')} ${size.lines === 1 ? 'line' : 'lines'}, ${bytesText(size.bytes)})`}
            </button>
          ) : null}
          {!wasCut && value.length > MENU_CHARS ? (
            <button type="button" className="text-accent underline" onClick={() => void copyText(value, label)}>
              copy the whole value
            </button>
          ) : null}
        </span>
      ) : null}
      {wasCut ? (
        <div className="text-xs text-muted" data-testid="cut-note">
          Cut by the plugin; {bytesText(cut)} in full.{' '}
          {whole.final ? (
            <span>The agent does not send this record whole.</span>
          ) : whole.fetching ? (
            <span>Loading it whole…</span>
          ) : whole.error ? (
            <span>
              Could not load it whole: {whole.error}.{' '}
              <button type="button" className="text-accent underline" onClick={whole.load}>
                Try again
              </button>
            </span>
          ) : (
            <button type="button" className="text-accent underline" onClick={whole.load}>
              Load whole
            </button>
          )}
        </div>
      ) : null}
    </div>
  );
}

// ---------------------------------------------------------------------------
// A map body (`body.*` fields) as a tree

function BodyTree({ nodes, whole, open, depth = 0 }: { nodes: readonly BodyNode[]; whole: WholeState; open: boolean; depth?: number }) {
  const [all, setAll] = useState(false);
  const shown = all ? nodes : nodes.slice(0, GROUP_FIRST);
  return (
    <ul className={depth > 0 ? 'ml-3 border-l border-line pl-2' : ''} role={depth === 0 ? 'tree' : 'group'} aria-label={depth === 0 ? 'Body' : undefined}>
      {shown.map((n) => (
        <BodyItem key={n.path} node={n} whole={whole} open={open} depth={depth} />
      ))}
      {shown.length < nodes.length ? (
        <li>
          <button type="button" className="rounded border border-line px-2 py-0.5" onClick={() => setAll(true)}>
            Show all {nodes.length}
          </button>
        </li>
      ) : null}
    </ul>
  );
}

function BodyItem({ node, whole, open, depth }: { node: BodyNode; whole: WholeState; open: boolean; depth: number }) {
  const hl = useContext(HlContext);
  const [folded, setFolded] = useState(false);
  const inner = node.children.length > 0;
  const holdsCurrent = hl.currentPath !== null && hl.currentPath.startsWith(`${node.path}.`);
  const isFolded = folded && !open && !holdsCurrent;
  const w = useWhole(`n:${node.path}`);
  return (
    <li role="treeitem" aria-expanded={inner ? !isFolded : undefined} aria-selected={false} data-path={node.path}>
      <div className="grid grid-cols-[minmax(6rem,40%)_minmax(0,1fr)] gap-x-2">
        <span className="flex min-w-0 items-center text-muted">
          {inner ? (
            <button type="button" aria-label={`${isFolded ? 'Unfold' : 'Fold'} ${node.name}`} className="w-3 text-muted" onClick={() => setFolded(!isFolded)}>
              {isFolded ? '▸' : '▾'}
            </button>
          ) : null}
          <Tooltip content={node.path}>
            <span className={`truncate font-mono ${ringClass(w)}`} data-current={w === 'current' || undefined}>
              <Marked k={`n:${node.path}`} text={node.name} />
            </span>
          </Tooltip>
        </span>
        <span className="min-w-0">
          {node.values.map((v, i) => (
            <ValueLine key={i} mkey={`v:${node.path}:${i}`} fieldKey={node.path} value={v} cut={node.cut[i] ?? null} whole={whole} label={node.name} />
          ))}
        </span>
      </div>
      {inner && !isFolded ? <BodyTree nodes={node.children} whole={whole} open={open} depth={depth + 1} /> : null}
    </li>
  );
}

// ---------------------------------------------------------------------------
// A JSON text body as a tree: opened in part at first, every node's children drawn in part

function JsonTree({ root, nodes, filtering, whole }: { root: JNode; nodes: readonly JNode[]; filtering: boolean; whole: WholeState }) {
  const hl = useContext(HlContext);
  const [toggled, setToggled] = useState<{ root: JNode; open: Set<string> }>(() => ({ root, open: initiallyOpen(root) }));
  const open = toggled.root === root ? toggled.open : initiallyOpen(root);
  // While searching, the parents of the first matches and of the current one open, whatever was folded.
  const forced = useMemo(() => {
    const s = new Set<string>();
    if (!filtering) return s;
    let n = 0;
    for (const m of hl.found.matches) {
      if (!m.key.startsWith('j')) continue;
      for (const a of ancestorsOf(m.key.slice(3))) s.add(a);
      if (++n >= JSON_FIRST * 2) break;
    }
    return s;
  }, [filtering, hl.found]);
  const toggle = (path: string, isOpen: boolean) => {
    const next = new Set(open);
    if (isOpen) next.delete(path);
    else next.add(path);
    setToggled({ root, open: next });
  };
  const holds = hl.currentPath && hl.current?.key.startsWith('j') ? new Set(ancestorsOf(hl.currentPath)) : null;
  const ctx: JCtx = { open, forced, holds, toggle, whole };
  return (
    <ul role="tree" aria-label="Body" data-testid="json-tree">
      <JsonChildren nodes={nodes} ctx={ctx} />
    </ul>
  );
}

interface JCtx {
  open: Set<string>;
  forced: Set<string>;
  holds: Set<string> | null;
  toggle(path: string, isOpen: boolean): void;
  whole: WholeState;
}

function JsonChildren({ nodes, ctx }: { nodes: readonly JNode[]; ctx: JCtx }) {
  const hl = useContext(HlContext);
  const [count, setCount] = useState(JSON_FIRST);
  // The current match among the children not drawn yet: draw up to it.
  let need = count;
  if (hl.currentPath && hl.current?.key.startsWith('j'))
    for (let i = count; i < nodes.length; i++) {
      const p = nodes[i]!.path;
      if (hl.currentPath === p || hl.currentPath.startsWith(`${p}/`)) {
        need = i + 1;
        break;
      }
    }
  const shown = nodes.slice(0, need);
  return (
    <>
      {shown.map((n) => (
        <JsonItem key={n.path} node={n} ctx={ctx} />
      ))}
      {shown.length < nodes.length ? (
        <li>
          <button type="button" className="rounded border border-line px-2 py-0.5 text-xs" onClick={() => setCount(need + JSON_FIRST)}>
            Show {Math.min(JSON_FIRST, nodes.length - shown.length)} more of {nodes.length.toLocaleString('en-US')}
          </button>
        </li>
      ) : null}
    </>
  );
}

function JsonItem({ node, ctx }: { node: JNode; ctx: JCtx }) {
  const inner = node.kind === 'object' || node.kind === 'array';
  const isOpen = inner && (ctx.open.has(node.path) || ctx.forced.has(node.path) || (ctx.holds?.has(node.path) ?? false));
  const w = useWhole(`jn:${node.path}`);
  return (
    <li role="treeitem" aria-expanded={inner ? isOpen : undefined} aria-selected={false} data-path={node.path}>
      <div className="grid grid-cols-[minmax(6rem,40%)_minmax(0,1fr)] gap-x-2">
        <span className="flex min-w-0 items-center text-muted">
          {inner ? (
            <button type="button" aria-label={`${isOpen ? 'Fold' : 'Unfold'} ${node.key}`} className="w-3 shrink-0 text-muted" onClick={() => ctx.toggle(node.path, isOpen)}>
              {isOpen ? '▾' : '▸'}
            </button>
          ) : (
            <span className="w-3 shrink-0" />
          )}
          <span className={`truncate font-mono ${ringClass(w)}`} title={node.path}>
            <Marked k={`jn:${node.path}`} text={node.key} />
          </span>
        </span>
        <span className="min-w-0">
          {inner ? (
            <span className="font-mono text-xs text-muted">{innerWords(node)}</span>
          ) : node.kind === 'string' ? (
            <ValueLine mkey={`jv:${node.path}`} fieldKey={`body${node.path}`} value={node.value} cut={null} whole={ctx.whole} label={node.key} menu="copy" />
          ) : (
            <span className={`font-mono ${node.kind === 'null' ? 'text-muted' : 'text-accent'}`}>
              <Marked k={`jv:${node.path}`} text={node.value} />
            </span>
          )}
        </span>
      </div>
      {isOpen ? (
        <ul role="group" className="ml-3 border-l border-line pl-2">
          <JsonChildren nodes={node.children} ctx={ctx} />
        </ul>
      ) : null}
    </li>
  );
}
