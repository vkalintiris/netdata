// The record tab: the record's own facts, the body (text or a tree), and Attributes, Scope and Resource
// as groups that fold; the panel's search box filters all of them by name and value. Wide records stay
// usable: a group draws its first entries until asked for all, and long values fold.

import { useMemo, useState, type ReactNode } from 'react';
import { parseNanos, type Row } from '../../api/wire';
import { FieldMark } from '../../components/FieldMark';
import { LevelMark } from '../../components/LevelMark';
import { TimeText } from '../../components/TimeText';
import { ValueMenu } from '../../components/ValueMenu';
import { Tooltip } from '../../components/ui/Tooltip';
import { shortName } from '../../lib/fieldpath';
import { lookOf } from '../../lib/level';
import type { Zone } from '../../lib/time';
import type { LoadedRow } from '../../state/rows';
import {
  bodyTree,
  bytesText,
  countLeaves,
  cutMap,
  filterEntries,
  filterTree,
  flagsText,
  groupsOf,
  matchesText,
  TIME_SOURCE_WORDS,
  type BodyNode,
  type Entry,
  type GroupId,
} from './model';

/** Entries a group draws before "show all": enough to read, few enough for records with hundreds. */
export const GROUP_FIRST = 100;
/** A value longer than this, or with more lines, is folded. */
export const FOLD_CHARS = 600;
export const FOLD_LINES = 8;

export interface WholeState {
  /** Every value is whole (nothing was cut, or the record was asked with `record`). */
  whole: boolean;
  fetching: boolean;
  error: string | null;
  load(): void;
}

export function RecordFields({ rec, zone, whole, folded, onFold }: { rec: LoadedRow; zone: Zone; whole: WholeState; folded: ReadonlySet<GroupId>; onFold(g: GroupId): void }) {
  const [term, setTerm] = useState('');
  const { row, resource, scope } = rec;
  const groups = useMemo(() => groupsOf(row, resource, scope), [row, resource, scope]);
  const tree = useMemo(() => bodyTree(row.fields, cutMap(row)), [row]);
  const filtering = term.trim() !== '';
  const bodyText = row.body !== undefined && matchesText(term, 'body', row.body) ? row.body : null;
  const shownTree = useMemo(() => filterTree(tree, term), [tree, term]);
  const facts = factsOf(row).filter((f) => matchesText(term, f.name, ...f.texts));
  const bodyCut = cutMap(row).get('body') ?? [];

  const shownGroups = groups.filter((g) => g.id !== 'body').map((g) => ({ ...g, entries: filterEntries(g.entries, term), total: g.entries.length }));
  let matches = facts.length + (bodyText !== null ? 1 : 0) + countLeaves(shownTree);
  for (const g of shownGroups) matches += g.entries.length;

  return (
    <div className="flex flex-col gap-2" data-testid="record-fields">
      <input
        type="search"
        value={term}
        onChange={(e) => setTerm(e.target.value)}
        placeholder="Filter this record's fields by name or value"
        aria-label="Filter this record's fields by name or value"
        className="w-full rounded border border-line bg-bg px-2 py-1"
        data-testid="record-filter"
      />
      {filtering && matches === 0 ? <div className="text-muted">No field of this record matches “{term.trim()}”.</div> : null}

      {facts.length > 0 ? (
        <dl className="grid grid-cols-[8rem_minmax(0,1fr)] gap-x-2 gap-y-0.5" data-testid="record-facts">
          {facts.map((f) => (
            <FactRow key={f.name} name={f.name}>
              {f.render(zone)}
            </FactRow>
          ))}
        </dl>
      ) : null}

      {!filtering || bodyText !== null || shownTree.length > 0 ? (
        <GroupBox id="body" title="Body" count={bodyText !== null ? null : countLeaves(shownTree)} total={null} folded={folded.has('body')} onFold={onFold}>
          {bodyText !== null ? (
            <ValueLine fieldKey="body" value={bodyText} cut={bodyCut[0] ?? null} whole={whole} />
          ) : row.body === undefined && tree.length === 0 ? (
            <div className="text-muted">The record has no body.</div>
          ) : (
            <BodyTree nodes={shownTree} whole={whole} open={filtering} />
          )}
        </GroupBox>
      ) : null}

      {shownGroups.map((g) =>
        filtering && g.entries.length === 0 ? null : (
          <GroupBox key={g.id} id={g.id} title={g.title} count={g.entries.length} total={filtering ? g.total : null} folded={folded.has(g.id)} onFold={onFold}>
            {g.total === 0 ? <div className="text-muted">None.</div> : <Entries entries={g.entries} whole={whole} />}
          </GroupBox>
        ),
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------
// The record's own facts

interface Fact {
  name: string;
  /** What the search box matches besides the name. */
  texts: string[];
  render(zone: Zone): ReactNode;
}

function factsOf(row: Row): Fact[] {
  const out: Fact[] = [];
  const t = parseNanos(row.t);
  out.push({
    name: 'time',
    texts: [row.t, TIME_SOURCE_WORDS[row.t_source]],
    render: (zone) => (
      <span data-testid="record-time">
        <TimeText ns={t} zone={zone} precision="ns" />
        <span className="ml-1 text-xs text-muted" data-testid="record-time-source">
          ({TIME_SOURCE_WORDS[row.t_source]})
        </span>
      </span>
    ),
  });
  if (row.observed !== undefined) {
    const o = parseNanos(row.observed);
    out.push({ name: 'observed', texts: [row.observed], render: (zone) => <TimeText ns={o} zone={zone} precision="ns" /> });
  }
  const look = lookOf(row.level);
  out.push({
    name: 'level',
    texts: [look.name, row.level ?? '', row.severity_text ?? '', row.severity_number === undefined ? '' : String(row.severity_number)],
    render: () => (
      <span className="flex flex-wrap items-center gap-1" data-testid="record-level">
        <ValueMenu fieldKey="level" value={row.level}>
          <button type="button" className="rounded px-0.5 hover:bg-accent/20">
            <LevelMark level={row.level} withName />
          </button>
        </ValueMenu>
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
        ) : (
          <span className="text-muted">no severity was sent</span>
        )}
      </span>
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
    out.push({ name: 'flags', texts: [text], render: () => <span className="font-mono">{text}</span> });
  }
  return out;
}

function FactRow({ name, children }: { name: string; children: ReactNode }) {
  return (
    <>
      <dt className="text-muted">{name}</dt>
      <dd className="min-w-0">{children}</dd>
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
  folded,
  onFold,
  children,
}: {
  id: GroupId;
  title: string;
  count: number | null;
  /** While filtering: the group's size before the filter. */
  total: number | null;
  folded: boolean;
  onFold(g: GroupId): void;
  children: ReactNode;
}) {
  const label = count === null ? '' : total !== null ? ` (${count} of ${total})` : ` (${count})`;
  return (
    <section data-testid={`group-${id}`} data-folded={folded}>
      <h3 className="border-b border-line">
        <button type="button" aria-expanded={!folded} onClick={() => onFold(id)} className="flex w-full items-center gap-1 py-0.5 text-left font-semibold">
          <span aria-hidden className="inline-block w-3 text-muted">
            {folded ? '▸' : '▾'}
          </span>
          {title}
          <span className="font-normal text-muted">{label}</span>
        </button>
      </h3>
      {folded ? null : <div className="pt-1">{children}</div>}
    </section>
  );
}

function Entries({ entries, whole }: { entries: readonly Entry[]; whole: WholeState }) {
  const [all, setAll] = useState(false);
  const shown = all ? entries : entries.slice(0, GROUP_FIRST);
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
  return (
    <Tooltip content={path}>
      <span className="inline-flex min-w-0 items-center gap-1" data-path={path}>
        <FieldMark path={path} />
        <span className="truncate font-mono">{shortName(path)}</span>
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
          <ValueLine key={i} fieldKey={entry.path} value={v} cut={entry.cut[i] ?? null} whole={whole} />
        ))}
      </dd>
    </>
  );
}

/** A value with the shared menu; long values fold; a value the plugin cut says so and loads whole on demand. */
export function ValueLine({ fieldKey, value, cut, whole }: { fieldKey: string; value: string; cut: number | null; whole: WholeState }) {
  const [open, setOpen] = useState(false);
  const lines = value.split('\n');
  const long = value.length > FOLD_CHARS || lines.length > FOLD_LINES;
  const shown = !long || open ? value : foldText(value, lines);
  const wasCut = cut !== null && !whole.whole;
  return (
    <div className="min-w-0" data-testid="value" data-folded={long && !open} data-cut={wasCut}>
      <ValueMenu fieldKey={fieldKey} value={value}>
        <button type="button" className="block w-full whitespace-pre-wrap break-all text-left font-mono hover:bg-accent/10">
          {shown}
          {long && !open ? <span className="text-muted">…</span> : null}
        </button>
      </ValueMenu>
      {long ? (
        <button type="button" className="text-xs text-accent underline" onClick={() => setOpen(!open)}>
          {open ? 'fold' : `show all (${lines.length} lines, ${bytesText(new TextEncoder().encode(value).length)})`}
        </button>
      ) : null}
      {wasCut ? (
        <div className="text-xs text-muted" data-testid="cut-note">
          Cut by the plugin; {bytesText(cut)} in full.{' '}
          {whole.fetching ? (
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

function foldText(value: string, lines: string[]): string {
  const byLines = lines.slice(0, FOLD_LINES).join('\n');
  return byLines.length > FOLD_CHARS ? value.slice(0, FOLD_CHARS) : byLines;
}

// ---------------------------------------------------------------------------
// A map body as a tree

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
  const [folded, setFolded] = useState(false);
  const inner = node.children.length > 0;
  const isFolded = folded && !open;
  return (
    <li role="treeitem" aria-expanded={inner ? !isFolded : undefined} aria-selected={false} data-path={node.path}>
      <div className="grid grid-cols-[minmax(6rem,40%)_minmax(0,1fr)] gap-x-2">
        <span className="flex min-w-0 items-center text-muted">
          {inner ? (
            <button type="button" aria-label={`${isFolded ? 'Unfold' : 'Fold'} ${node.name}`} className="w-3 text-muted" onClick={() => setFolded(!folded)}>
              {isFolded ? '▸' : '▾'}
            </button>
          ) : null}
          <Tooltip content={node.path}>
            <span className="truncate font-mono">{node.name}</span>
          </Tooltip>
        </span>
        <span className="min-w-0">
          {node.values.map((v, i) => (
            <ValueLine key={i} fieldKey={node.path} value={v} cut={node.cut[i] ?? null} whole={whole} />
          ))}
        </span>
      </div>
      {inner && !isFolded ? <BodyTree nodes={node.children} whole={whole} open={open} depth={depth + 1} /> : null}
    </li>
  );
}
