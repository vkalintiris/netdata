// The page-level explanation of an empty answer (design 3.9); how it is decided is in `empty.ts`.

import { nanosToMillis, type Issue } from '../../api/wire';
import type { PartState } from '../../api/parts';
import { Info } from '../../components/Info';
import { setRangeAsHistoryStep, widenRangeAsHistoryStep } from '../../state/actions';
import { PRESETS, parseSpan } from '../../state/address';
import { useFieldNames } from '../../state/fieldnames';
import { useNewestRecord, type Newest } from '../../state/newest';
import { scopedIssueLines } from '../../lib/coverage';
import { formatSeconds, zoneLabel } from '../../lib/time';
import { useQuestionTotal } from '../../state/stats';
import { useQuery, useQueryModel } from '../../state/query';
import { useAddressState } from '../../state/store';
import { comparisonWords, emptyOffers, hasServiceCondition, isFiltered, needsRangeNames, rangeIsEmpty, servicesAreEmpty, verdictOf, widerSpan, type Known, type Verdict } from './empty';
import { conditionText } from './words';

const btn = 'rounded border border-line bg-panel px-1.5 py-0.5';
const PRESET_SECONDS = PRESETS.map((p) => parseSpan(p)!);

const settled = (s: PartState) => s.kind === 'complete' || s.kind === 'incomplete';
const missingFiles = (issues: readonly Issue[]) => issues.some((i) => i.kind === 'source_failed' || i.kind === 'remote_unavailable');

/** The signals and the verdict for the current question, with the issues of the count behind it. */
export function useEmptyVerdict(): { verdict: Verdict; issues: readonly Issue[]; newest: Newest } {
  const query = useQuery();
  const total = useQuestionTotal();
  const matches: Known =
    total.state.kind === 'failed' ? { state: 'failed' } : total.done && total.total !== null ? { state: 'known', n: total.total } : { state: 'unknown' };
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
  const base = { matches, partial: total.state.kind === 'incomplete', filtered, serviceCondition: hasServiceCondition(query), rangeNames };
  const newest = useNewestRecord(rangeIsEmpty(base) === true || servicesAreEmpty(base));
  const ever = newest.state === 'found' ? 'received' : newest.state;
  return { verdict: verdictOf({ ...base, ever }), issues: total.issues ?? [], newest };
}

export function EmptyState() {
  const { verdict, issues, newest } = useEmptyVerdict();
  if (verdict.kind === 'none') return null;
  return <EmptyMessage verdict={verdict} issues={issues} newest={newest} />;
}

/**
 * Why "nothing" covers only part of the range: the count's own issues in the shared words ("In the counted
 * range: 2 files could not be read"); a count marked incomplete without them says so generally.
 */
export function incompleteWords(issues: readonly Issue[]): string {
  const lines = scopedIssueLines(issues, 'counted');
  if (lines.length === 0) return ' The count is incomplete: this speaks only of what could be read.';
  // Every line opens with the same scope ("In the counted range: "): said once, the reasons joined.
  const at = lines[0]!.indexOf(': ') + 2;
  const scope = lines[0]!.slice(0, at);
  const reasons = lines.map((l) => (l.startsWith(scope) ? l.slice(at) : l));
  return ` ${scope}${reasons.join('; ')}. This speaks only of the files that could be read.`;
}

const box = 'flex flex-wrap items-center gap-2 border-b border-line bg-bg px-3 py-1.5 text-xs';

export function EmptyMessage({
  verdict,
  issues = [],
  newest = { state: 'unknown' },
}: {
  verdict: Exclude<Verdict, { kind: 'none' }>;
  issues?: readonly Issue[];
  newest?: Newest;
}) {
  const { address, window } = useAddressState();
  const model = useQueryModel();
  const range = address.range;
  const span = range.kind === 'relative' ? range.seconds : range.before - range.after;
  // The newest record matters only where the range holds no logs (or none of the services asked for); under
  // other conditions the range has records.
  const noLogs = verdict.kind === 'no-logs' || verdict.kind === 'no-service-logs';
  const newestS = noLogs && newest.state === 'found' ? nanosToMillis(BigInt(newest.t)) / 1000 : null;
  const offers = emptyOffers(window, widerSpan(span, PRESET_SECONDS), newestS);
  const wider = offers.widen;
  const last = model.where[model.where.length - 1];
  const incomplete = verdict.kind !== 'never' && verdict.partial ? incompleteWords(issues) : '';

  const widen = wider ? (
    <button type="button" className={btn} onClick={() => widenRangeAsHistoryStep(wider)} data-testid="empty-widen">
      Widen the range to {PRESETS[PRESET_SECONDS.indexOf(wider)]}
    </button>
  ) : null;

  if (verdict.kind === 'never') return <NeverReceived />;
  const goNewest =
    offers.newest && newestS !== null ? (
      <button type="button" className={btn} onClick={() => setRangeAsHistoryStep({ kind: 'absolute', ...offers.newest! })} data-testid="empty-newest">
        Go to the newest logs ({formatSeconds(Math.floor(newestS), address.zone)} {zoneLabel(address.zone, newestS * 1000)})
      </button>
    ) : null;
  const removeLast = last ? (
    <button type="button" className={btn} onClick={() => model.removeCondition(last)} data-testid="empty-remove-last">
      Remove “{conditionText(last)}”
    </button>
  ) : null;
  if (verdict.kind === 'no-service-logs')
    return (
      <div role="status" className={box} data-testid="empty-state" data-kind={verdict.kind}>
        <span>
          <strong>The services in the conditions have no logs in this range.</strong>
          {incomplete}
        </span>
        {removeLast}
        {goNewest}
        {widen}
      </div>
    );
  return (
    <div role="status" className={box} data-testid="empty-state" data-kind={verdict.kind}>
      {verdict.kind === 'no-match' ? (
        <>
          <span>
            <strong>Nothing matches these conditions in this range.</strong> The range holds other logs.
            {comparisonWords(model)}
            {incomplete}
          </span>
          {removeLast}
          {model.text ? (
            <button type="button" className={btn} onClick={() => model.setText({ value: '' })} data-testid="empty-clear-text">
              Clear the search text
            </button>
          ) : null}
          {widen}
        </>
      ) : (
        <>
          <span>
            <strong>No logs arrived in this range.</strong> This node has logs from other times.{incomplete}
          </span>
          {goNewest}
          {widen}
        </>
      )}
    </div>
  );
}

/** How to send logs: the standard OTLP exporter settings inline; the Collector and the listener behind a mark. */
function NeverReceived() {
  return (
    <div role="status" className={`${box} items-start`} data-testid="empty-state" data-kind="never">
      <div className="flex flex-col gap-1" data-testid="empty-never">
        <span>
          <strong>This node has not received any OpenTelemetry logs yet.</strong> To send some from an application that uses an
          OpenTelemetry SDK, set these environment variables, with <code>NODE</code> the address of this node:
        </span>
        <pre className="w-fit rounded bg-panel px-2 py-1 font-mono">
          {['OTEL_LOGS_EXPORTER=otlp', 'OTEL_EXPORTER_OTLP_PROTOCOL=grpc', 'OTEL_EXPORTER_OTLP_ENDPOINT=http://NODE:4317'].join('\n')}
        </pre>
      </div>
      <Info label="More about sending logs">
        <div className="flex flex-col gap-1" data-testid="empty-never-how">
          <span>
            From an OpenTelemetry Collector, add the <code>otlp_grpc</code> exporter with <code>endpoint: NODE:4317</code> to a logs
            pipeline.
          </span>
          <span>
            The plugin listens on <code>127.0.0.1:4317</code> by default, so only senders on this node reach it. To accept other
            hosts, set <code>receivers.otlp.protocols.grpc.endpoint</code> in <code>otel.yaml</code>.
          </span>
        </div>
      </Info>
    </div>
  );
}
