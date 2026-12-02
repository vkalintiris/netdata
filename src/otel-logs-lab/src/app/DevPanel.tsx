// The fake plugin's switches, in development builds only. With a real agent they change nothing. It also
// shows drift (answers that do not match `wire.ts`, checked in development only) as a notice.

import { useSyncExternalStore } from 'react';
import { answerSource, subscribeAnswerSource } from '../api/client';
import { FAIL_KINDS, SCENARIOS } from '../fake/headers';
import { useConnection } from '../state/connection';
import { useOwnParams } from '../state/store';

/** Drift per operation, from the page-wide call outcomes. */
function DriftNotice() {
  const drift = useConnection().understanding.filter((u) => u.failure.kind === 'drift');
  if (drift.length === 0) return null;
  return (
    <div role="status" className="w-full text-amber-800 dark:text-amber-200" data-testid="drift-notice">
      {drift.map((d) => (
        <div key={d.op ?? ''}>
          Drift in {d.op ?? 'an answer'} ({d.calls} {d.calls === 1 ? 'answer' : 'answers'}):{' '}
          {d.failure.kind === 'drift' ? d.failure.problems.slice(0, 3).join('; ') : ''}
        </div>
      ))}
    </div>
  );
}

export function DevPanel() {
  const [lab, setLab] = useOwnParams('lab');
  const answered = useSyncExternalStore(subscribeAnswerSource, answerSource, answerSource);
  if (answered === 'agent') {
    return (
      <div className="flex flex-wrap items-center gap-2 border-t border-line px-3 py-1 text-xs text-muted" data-testid="dev-panel">
        <span>An agent answers: the fake plugin's switches are off.</span>
        <DriftNotice />
      </div>
    );
  }
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-line px-3 py-1 text-xs text-muted" data-testid="dev-panel">
      <span>fake plugin</span>
      <label className="flex items-center gap-1">
        scenario
        <select className="rounded border border-line bg-panel px-1" value={lab.fake} onChange={(e) => setLab({ fake: e.target.value })}>
          {SCENARIOS.map((s) => (
            <option key={s}>{s}</option>
          ))}
        </select>
      </label>
      {lab.fake === 'failing' ? (
        <label className="flex items-center gap-1">
          every call
          <select className="rounded border border-line bg-panel px-1" value={lab.fail} onChange={(e) => setLab({ fail: e.target.value })}>
            <option value="">answers, continuations fail</option>
            {FAIL_KINDS.map((s) => (
              <option key={s}>{s}</option>
            ))}
          </select>
        </label>
      ) : null}
      <label className="flex items-center gap-1">
        seed
        <input className="w-14 rounded border border-line bg-panel px-1" defaultValue={lab.seed} onBlur={(e) => setLab({ seed: e.target.value || '1' })} />
      </label>
      {lab.fakenow ? <span>clock frozen at {new Date(Number(lab.fakenow)).toISOString()}</span> : null}
      <DriftNotice />
    </div>
  );
}
