// The page-level explanation of an empty answer (design 3.9); how it is decided is in `empty.ts`.

import type { PartState } from '../../api/parts';
import { useSingleCall } from '../../api/useParts';
import type { Condition, FieldsRequest, Issue } from '../../api/wire';
import { PRESETS, parseSpan } from '../../state/address';
import { useFieldNames } from '../../state/fieldnames';
import { describeCondition, useQuery, useQueryModel } from '../../state/query';
import { useStatsValues } from '../../state/stats';
import { useAddressState } from '../../state/store';
import { hasServiceCondition, isFiltered, matchesOfQuery, needsRangeNames, rangeIsEmpty, verdictOf, widerSpan, type Known, type Verdict } from './empty';
import { widenTo } from './widen';

const btn = 'rounded border border-line px-1.5 py-0.5';

function conditionText(c: Condition): string {
  const w = describeCondition(c);
  const values = w.values.map((v) => (v === null ? 'no value' : v)).join(', ');
  return [w.name, w.verb, values, w.suffix ?? ''].filter((s) => s !== '').join(' ');
}
const PRESET_SECONDS = PRESETS.map((p) => parseSpan(p)!);

const settled = (s: PartState) => s.kind === 'complete' || s.kind === 'incomplete';
const missingFiles = (issues: readonly Issue[]) => issues.some((i) => i.kind === 'source_failed' || i.kind === 'remote_unavailable');

/** The signals and the verdict for the current question. */
export function useEmptyVerdict(): Verdict {
  const query = useQuery();
  const { resolvedAt } = useAddressState();
  // Registered with the chart's timeline in the same commit, so it rides in the same `stats` request.
  const level = useStatsValues('level');
  const matches: Known =
    level.state.kind === 'failed'
      ? { state: 'failed' }
      : settled(level.state) && level.data?.countable
        ? { state: 'known', n: matchesOfQuery(level.data, query.where) }
        : { state: 'unknown' };
  const filtered = isFiltered(query);
  const names = useFieldNames(needsRangeNames({ matches, filtered }));
  const rangeNames: Known =
    names.state.kind === 'failed'
      ? { state: 'failed' }
      : settled(names.state)
        ? // Files not read leave the answer open: nothing is concluded from them.
          names.names.length === 0 && missingFiles(names.issues)
          ? { state: 'failed' }
          : { state: 'known', n: names.names.length }
        : { state: 'unknown' };
  const base = { matches, partial: missingFiles(level.issues), filtered, serviceCondition: hasServiceCondition(query), rangeNames };
  const empty = rangeIsEmpty({ ...base, everNames: { state: 'unknown' } });
  // All time is up to now, also when the range lies in the past; "now" is when this question was resolved,
  // so that it does not change from one render to the next. `useSingleCall` keys the call by its content.
  const everBefore = Math.max(query.before, Math.floor(resolvedAt / 1000) + 1);
  const probe: FieldsRequest | null = empty
    ? { op: 'fields', after: 1, before: everBefore, limit: 1, ...(query.tenant !== undefined ? { tenant: query.tenant } : {}) }
    : null;
  const ever = useSingleCall('fields', probe);
  const everNames: Known =
    ever.kind === 'done'
      ? ever.data.fields.length === 0 && (ever.data.status.issues ?? []).length > 0
        ? { state: 'failed' }
        : { state: 'known', n: ever.data.fields.length }
      : ever.kind === 'failed'
        ? { state: 'failed' }
        : { state: 'unknown' };
  return verdictOf({ ...base, everNames });
}

export function EmptyState() {
  const verdict = useEmptyVerdict();
  if (verdict.kind === 'none') return null;
  return <EmptyMessage verdict={verdict} />;
}

export function EmptyMessage({ verdict }: { verdict: Exclude<Verdict, { kind: 'none' }> }) {
  const { address } = useAddressState();
  const model = useQueryModel();
  const range = address.range;
  const span = range.kind === 'relative' ? range.seconds : range.before - range.after;
  const wider = widerSpan(span, PRESET_SECONDS);
  const last = model.where[model.where.length - 1];

  const widen = wider ? (
    <button type="button" className={btn} onClick={() => widenTo(wider)} data-testid="empty-widen">
      Widen the range to {PRESETS[PRESET_SECONDS.indexOf(wider)]}
    </button>
  ) : null;

  return (
    <div role="status" className="basis-full rounded border border-line bg-bg px-2 py-1 text-xs" data-testid="empty-state" data-kind={verdict.kind}>
      {verdict.kind === 'no-match' ? (
        <div className="flex flex-wrap items-center gap-2">
          <span>
            <strong>The conditions matched nothing in this range</strong>
            {verdict.partial ? ' (in the files that could be read)' : ''}. The range holds logs.
          </span>
          {last ? (
            <button type="button" className={btn} onClick={() => model.removeCondition(last)} data-testid="empty-remove-last">
              Remove the last condition ({conditionText(last)})
            </button>
          ) : null}
          {model.text ? (
            <button type="button" className={btn} onClick={() => model.setText({ value: '' })} data-testid="empty-clear-text">
              Clear the free text
            </button>
          ) : null}
          {widen}
        </div>
      ) : verdict.kind === 'no-logs' ? (
        <div className="flex flex-wrap items-center gap-2">
          <span>
            <strong>There are no logs in this range</strong>
            {verdict.partial ? ' (in the files that could be read)' : ''}. This node has received logs at other times.
          </span>
          {widen}
        </div>
      ) : (
        <NeverReceived />
      )}
    </div>
  );
}

/** How to send logs: the standard OTLP exporter settings, and the plugin's documented listener. */
function NeverReceived() {
  return (
    <div className="flex flex-col gap-1" data-testid="empty-never">
      <strong>This node has not received OpenTelemetry logs.</strong>
      <span>
        Send logs to it with OTLP. The plugin listens for OTLP/gRPC on port 4317 (on <code>127.0.0.1</code> by default; set{' '}
        <code>receivers.otlp.protocols.grpc.endpoint</code> in <code>otel.yaml</code> to accept other hosts). In an application
        that uses an OpenTelemetry SDK, set:
      </span>
      <pre className="overflow-auto rounded bg-panel p-1 font-mono">
        {['OTEL_LOGS_EXPORTER=otlp', 'OTEL_EXPORTER_OTLP_PROTOCOL=grpc', 'OTEL_EXPORTER_OTLP_ENDPOINT=http://<this node>:4317'].join('\n')}
      </pre>
      <span>
        From an OpenTelemetry Collector, add the <code>otlp_grpc</code> exporter with <code>endpoint: &lt;this node&gt;:4317</code> to a
        logs pipeline.
      </span>
    </div>
  );
}
