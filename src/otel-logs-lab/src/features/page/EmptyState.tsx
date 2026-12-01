// The page-level explanation of an empty answer (design 3.9); how it is decided is in `empty.ts`.

import type { Issue } from '../../api/wire';
import type { PartState } from '../../api/parts';
import { Info } from '../../components/Info';
import { widenRangeAsHistoryStep } from '../../state/actions';
import { PRESETS, parseSpan } from '../../state/address';
import { useEverReceived, useFieldNames } from '../../state/fieldnames';
import { useQuery, useQueryModel } from '../../state/query';
import { useAddressState } from '../../state/store';
import { hasServiceCondition, isFiltered, needsRangeNames, rangeIsEmpty, verdictOf, widerSpan, type Known, type Verdict } from './empty';
import { useStableQuestionTotal } from './total';
import { conditionText } from './words';

const btn = 'rounded border border-line bg-panel px-1.5 py-0.5';
const PRESET_SECONDS = PRESETS.map((p) => parseSpan(p)!);

const settled = (s: PartState) => s.kind === 'complete' || s.kind === 'incomplete';
const missingFiles = (issues: readonly Issue[]) => issues.some((i) => i.kind === 'source_failed' || i.kind === 'remote_unavailable');

/** The signals and the verdict for the current question. */
export function useEmptyVerdict(): Verdict {
  const query = useQuery();
  const total = useStableQuestionTotal();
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
  const ever = useEverReceived(rangeIsEmpty(base) === true);
  return verdictOf({ ...base, ever: ever.state });
}

export function EmptyState() {
  const verdict = useEmptyVerdict();
  if (verdict.kind === 'none') return null;
  return <EmptyMessage verdict={verdict} />;
}

const box = 'flex flex-wrap items-center gap-2 border-b border-line bg-bg px-3 py-1.5 text-xs';

export function EmptyMessage({ verdict }: { verdict: Exclude<Verdict, { kind: 'none' }> }) {
  const { address } = useAddressState();
  const model = useQueryModel();
  const range = address.range;
  const span = range.kind === 'relative' ? range.seconds : range.before - range.after;
  const wider = widerSpan(span, PRESET_SECONDS);
  const last = model.where[model.where.length - 1];
  const incomplete = verdict.kind !== 'never' && verdict.partial ? ' Some files could not be read, so this covers the files that could.' : '';

  const widen = wider ? (
    <button type="button" className={btn} onClick={() => widenRangeAsHistoryStep(wider)} data-testid="empty-widen">
      Widen the range to {PRESETS[PRESET_SECONDS.indexOf(wider)]}
    </button>
  ) : null;

  if (verdict.kind === 'never') return <NeverReceived />;
  return (
    <div role="status" className={box} data-testid="empty-state" data-kind={verdict.kind}>
      {verdict.kind === 'no-match' ? (
        <>
          <span>
            <strong>Nothing matches these conditions in this range.</strong> The range holds other logs.{incomplete}
          </span>
          {last ? (
            <button type="button" className={btn} onClick={() => model.removeCondition(last)} data-testid="empty-remove-last">
              Remove “{conditionText(last)}”
            </button>
          ) : null}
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
